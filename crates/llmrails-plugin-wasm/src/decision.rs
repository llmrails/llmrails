//! What a plugin returned. The JSON wire shape is documented in
//! `docs/internals/plugins.md` — kept in lock-step with the schema in
//! `crates/llmrails-plugin-wasm/src/decision.rs`.
//!
//! ```json
//! { "decision": "continue" }
//! { "decision": "reject", "status": 429, "reason": "tenant over budget" }
//! { "decision": "mutate", "set_headers": [["x-trace", "abc"]] }
//! ```

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    #[serde(rename = "continue")]
    Continue,
    Reject {
        status: u16,
        #[serde(default)]
        reason: String,
    },
    Mutate {
        #[serde(default)]
        set_headers: Vec<(String, String)>,
    },
}

impl Decision {
    pub fn is_continue(&self) -> bool {
        matches!(self, Self::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn parses_continue() {
        let v: Decision = serde_json::from_str(r#"{"decision":"continue"}"#).unwrap();
        assert_eq!(v, Decision::Continue);
    }

    #[test]
    fn parses_reject() {
        let v: Decision =
            serde_json::from_str(r#"{"decision":"reject","status":429,"reason":"over"}"#).unwrap();
        assert_eq!(
            v,
            Decision::Reject {
                status: 429,
                reason: "over".into()
            }
        );
    }

    #[test]
    fn parses_mutate_default_headers() {
        let v: Decision = serde_json::from_str(r#"{"decision":"mutate"}"#).unwrap();
        assert_eq!(
            v,
            Decision::Mutate {
                set_headers: vec![]
            }
        );
    }

    #[test]
    fn parses_mutate_with_headers() {
        let v: Decision = serde_json::from_str(
            r#"{"decision":"mutate","set_headers":[["x-trace","abc"]]}"#,
        )
        .unwrap();
        assert_eq!(
            v,
            Decision::Mutate {
                set_headers: vec![("x-trace".into(), "abc".into())]
            }
        );
    }

    #[test]
    fn rejects_unknown_decision() {
        assert!(serde_json::from_str::<Decision>(r#"{"decision":"yolo"}"#).is_err());
    }
}
