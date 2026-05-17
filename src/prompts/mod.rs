//! Request-time prompt resolution.
//!
//! The proxy lets callers reference a stored [`Prompt`] by name (and
//! optionally version + variables) instead of writing the whole
//! template inline. This module owns the request-side surface:
//!
//! * [`PromptRef`] — the structured (or shorthand-string) field a
//!   caller embeds in their request body to say "use prompt X."
//! * [`resolve`] — looks the prompt up in the etcd-backed
//!   [`PromptsStore`], validates the supplied variables against the
//!   prompt's declared spec, and renders the `{{placeholder}}` body
//!   to a finished string.
//!
//! Today only the chat-completions adapter wires this in; the
//! resolved string is prepended as a `system` message. Messages /
//! Responses adapters get the same treatment in follow-up PRs.
//!
//! [`Prompt`]: crate::config::entities::Prompt
//! [`PromptsStore`]: crate::config::entities::prompts::PromptsStore

use std::{collections::HashMap, sync::LazyLock};

use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::ToSchema;

use crate::config::entities::{Prompt, PromptVariable, prompts::PromptsStore};

/// `"prompt"` field on a request body. Either a bare string (the
/// prompt name) or a structured object with optional version and
/// caller-supplied variables.
///
/// Examples (in request JSON):
/// ```json
/// { "prompt": "summarise-article" }
/// { "prompt": { "id": "summarise-article",
///               "variables": { "article": "…" } } }
/// { "prompt": { "id": "summarise-article",
///               "version": 3,
///               "variables": { "article": "…" } } }
/// ```
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(untagged)]
pub enum PromptRef {
    /// Shorthand: just the prompt name. Equivalent to
    /// `PromptRef::Full { id, version: None, variables: empty }`.
    Name(String),
    /// Full form with optional version pin and variables.
    Full {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<u64>,
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        variables: HashMap<String, String>,
    },
}

impl PromptRef {
    pub fn name(&self) -> &str {
        match self {
            Self::Name(n) => n,
            Self::Full { id, .. } => id,
        }
    }

    pub fn variables(&self) -> Option<&HashMap<String, String>> {
        match self {
            Self::Name(_) => None,
            Self::Full { variables, .. } => Some(variables),
        }
    }

    pub fn version(&self) -> Option<u64> {
        match self {
            Self::Name(_) => None,
            Self::Full { version, .. } => *version,
        }
    }
}

/// Outcome of a successful [`resolve`] call.
#[derive(Debug, Clone)]
pub struct ResolvedPrompt {
    /// Final rendered string with all `{{placeholders}}` filled in.
    pub rendered: String,
    /// The resolved prompt's canonical name (matches the entity).
    pub prompt_name: String,
    /// The resolved prompt's current version. Useful for logging and
    /// for future "did we serve the version the caller pinned?"
    /// drift checks.
    pub prompt_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ResolveError {
    #[error("prompt '{0}' not found in the registry")]
    NotFound(String),
    #[error(
        "prompt '{prompt}' requires variable '{variable}' but none was provided and no default exists"
    )]
    MissingRequired { prompt: String, variable: String },
    #[error("prompt '{prompt}' template references unknown variable '{variable}'")]
    UnknownVariable { prompt: String, variable: String },
    #[error(
        "prompt '{prompt}' template contains invalid placeholder '{placeholder}' (variables must match [A-Za-z_][A-Za-z0-9_]*)"
    )]
    InvalidPlaceholder { prompt: String, placeholder: String },
    #[error(
        "prompt '{prompt}' is pinned to version {requested} but the registry currently holds version {actual}"
    )]
    VersionMismatch {
        prompt: String,
        requested: u64,
        actual: u64,
    },
}

/// Substitute variables into a prompt template and return the
/// rendered string. Pure function — exposed for tests; the
/// production entry point is [`resolve`].
pub fn render_template(
    prompt_name: &str,
    template: &str,
    provided: &HashMap<String, String>,
    spec: &[PromptVariable],
) -> Result<String, ResolveError> {
    // Build the effective variable map: provided > declared-default >
    // error if declared-required-and-missing. Variables the caller
    // supplied beyond the declared spec are passed through (Portkey
    // semantics — permissive on inputs).
    let mut effective: HashMap<String, String> = HashMap::new();
    for v in spec {
        if let Some(val) = provided.get(&v.name) {
            effective.insert(v.name.clone(), val.clone());
        } else if let Some(default) = &v.default {
            effective.insert(v.name.clone(), default.clone());
        } else if v.required.unwrap_or(false) {
            return Err(ResolveError::MissingRequired {
                prompt: prompt_name.into(),
                variable: v.name.clone(),
            });
        }
    }
    for (k, v) in provided {
        effective.entry(k.clone()).or_insert_with(|| v.clone());
    }

    let mut error: Option<ResolveError> = None;
    let rendered = PLACEHOLDER_RE.replace_all(template, |caps: &Captures| {
        if error.is_some() {
            return String::new();
        }
        let raw = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let name = raw.trim();
        if !is_valid_var_name(name) {
            error = Some(ResolveError::InvalidPlaceholder {
                prompt: prompt_name.into(),
                placeholder: raw.into(),
            });
            return String::new();
        }
        match effective.get(name) {
            Some(val) => val.clone(),
            None => {
                error = Some(ResolveError::UnknownVariable {
                    prompt: prompt_name.into(),
                    variable: name.into(),
                });
                String::new()
            }
        }
    });
    if let Some(e) = error {
        return Err(e);
    }
    Ok(rendered.into_owned())
}

/// Look the prompt up in `store`, validate the version pin if any,
/// and render the body with the caller-supplied variables.
///
/// Version-pin behaviour:
/// - No `version` in the [`PromptRef`] → render against the current
///   prompt content.
/// - `version` matches the current prompt → render against current.
/// - `version` differs from current → fetch the past snapshot from
///   `/prompt_versions/{id}/{N}` via [`PromptsStore::get_versioned`]
///   (added by 3.A.3 Phase 2B). On hit, render against that past
///   version's body and declared variables. On miss (snapshot was
///   pruned past the retention cap, or the pinned version was
///   never written) return [`ResolveError::VersionMismatch`].
pub async fn resolve(
    store: &PromptsStore,
    prompt_ref: &PromptRef,
) -> Result<ResolvedPrompt, ResolveError> {
    let name = prompt_ref.name();
    let entry = store
        .get_by_name(name)
        .ok_or_else(|| ResolveError::NotFound(name.into()))?;
    let current: &Prompt = &entry;

    let requested_version = prompt_ref.version();
    let prompt: Prompt = match requested_version {
        Some(v) if v != current.version => match store.get_versioned(&entry.id, v).await {
            Some(past) => past,
            None => {
                return Err(ResolveError::VersionMismatch {
                    prompt: current.name.clone(),
                    requested: v,
                    actual: current.version,
                });
            }
        },
        _ => current.clone(),
    };

    let empty = HashMap::new();
    let variables = prompt_ref.variables().unwrap_or(&empty);
    let rendered = render_template(&prompt.name, &prompt.body, variables, &prompt.variables)?;
    Ok(ResolvedPrompt {
        rendered,
        prompt_name: prompt.name.clone(),
        prompt_version: prompt.version,
    })
}

/// Matches `{{anything-with-no-inner-braces}}`. The inner capture
/// group lets the caller inspect (and validate) the placeholder
/// name. We intentionally don't support nested or escaped braces —
/// they bring template-injection corner cases that aren't worth the
/// complexity for v1.
static PLACEHOLDER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([^{}]*)\}\}").expect("valid placeholder regex"));

fn is_valid_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(name: &str, required: bool, default: Option<&str>) -> PromptVariable {
        PromptVariable {
            name: name.into(),
            description: None,
            required: Some(required),
            default: default.map(Into::into),
        }
    }

    #[test]
    fn render_substitutes_simple_placeholder() {
        let mut vars = HashMap::new();
        vars.insert("name".into(), "Alice".into());
        let out =
            render_template("p", "Hello {{name}}!", &vars, &[var("name", true, None)]).unwrap();
        assert_eq!(out, "Hello Alice!");
    }

    #[test]
    fn render_substitutes_multiple_placeholders() {
        let mut vars = HashMap::new();
        vars.insert("text".into(), "Hello".into());
        vars.insert("lang".into(), "fr".into());
        let out = render_template(
            "translate",
            "Translate {{text}} to {{lang}}",
            &vars,
            &[var("text", true, None), var("lang", true, None)],
        )
        .unwrap();
        assert_eq!(out, "Translate Hello to fr");
    }

    #[test]
    fn render_trims_whitespace_inside_placeholders() {
        let mut vars = HashMap::new();
        vars.insert("name".into(), "Alice".into());
        // Operators occasionally write `{{ name }}` for readability.
        let out =
            render_template("p", "Hi {{ name }}!", &vars, &[var("name", true, None)]).unwrap();
        assert_eq!(out, "Hi Alice!");
    }

    #[test]
    fn render_uses_declared_default_when_caller_omits() {
        let out = render_template(
            "p",
            "Lang: {{lang}}",
            &HashMap::new(),
            &[var("lang", false, Some("en"))],
        )
        .unwrap();
        assert_eq!(out, "Lang: en");
    }

    #[test]
    fn render_errors_on_missing_required_variable() {
        let err = render_template(
            "summarise",
            "Summarise {{article}}",
            &HashMap::new(),
            &[var("article", true, None)],
        )
        .unwrap_err();
        assert_eq!(
            err,
            ResolveError::MissingRequired {
                prompt: "summarise".into(),
                variable: "article".into(),
            }
        );
    }

    #[test]
    fn render_errors_on_unknown_placeholder_in_template() {
        // Template references {{x}} but the spec has no such variable
        // and the caller didn't pass one. We want a precise error so
        // the operator can fix the template OR add the variable to
        // the spec.
        let err = render_template(
            "broken",
            "Hello {{x}}",
            &HashMap::new(),
            &[var("y", false, None)],
        )
        .unwrap_err();
        assert_eq!(
            err,
            ResolveError::UnknownVariable {
                prompt: "broken".into(),
                variable: "x".into(),
            }
        );
    }

    #[test]
    fn render_rejects_invalid_placeholder_name() {
        // Placeholders that don't match the documented variable-name
        // grammar fail fast. Prevents a malformed template from
        // silently producing weird output.
        let err = render_template("p", "Hi {{1bad}}", &HashMap::new(), &[]).unwrap_err();
        assert_eq!(
            err,
            ResolveError::InvalidPlaceholder {
                prompt: "p".into(),
                placeholder: "1bad".into(),
            }
        );
    }

    #[test]
    fn render_allows_caller_to_pass_variables_outside_declared_spec() {
        // Permissive on inputs (matches Portkey). The spec is a
        // contract from the prompt author; callers can still pass
        // extras for templates that drift ahead of the declared
        // schema.
        let mut vars = HashMap::new();
        vars.insert("extra".into(), "value".into());
        let out = render_template(
            "p",
            "{{extra}}",
            &vars,
            &[], // empty spec
        )
        .unwrap();
        assert_eq!(out, "value");
    }

    #[test]
    fn render_no_placeholders_passes_through_unchanged() {
        let out = render_template(
            "p",
            "static text with no placeholders",
            &HashMap::new(),
            &[],
        )
        .unwrap();
        assert_eq!(out, "static text with no placeholders");
    }

    #[test]
    fn prompt_ref_name_shorthand_parses() {
        let r: PromptRef = serde_json::from_value(serde_json::json!("hello")).unwrap();
        assert_eq!(r.name(), "hello");
        assert!(r.variables().is_none());
        assert!(r.version().is_none());
    }

    #[test]
    fn prompt_ref_full_form_parses() {
        let r: PromptRef = serde_json::from_value(serde_json::json!({
            "id": "translate",
            "version": 3,
            "variables": {"text": "hi", "lang": "fr"},
        }))
        .unwrap();
        assert_eq!(r.name(), "translate");
        assert_eq!(r.version(), Some(3));
        assert_eq!(r.variables().unwrap().len(), 2);
    }

    #[test]
    fn is_valid_var_name_accepts_well_formed_names() {
        assert!(is_valid_var_name("foo"));
        assert!(is_valid_var_name("_foo"));
        assert!(is_valid_var_name("foo_bar_42"));
    }

    #[test]
    fn is_valid_var_name_rejects_malformed_names() {
        assert!(!is_valid_var_name(""));
        assert!(!is_valid_var_name("1foo"));
        assert!(!is_valid_var_name("foo-bar"));
        assert!(!is_valid_var_name("foo bar"));
        assert!(!is_valid_var_name("{{nested}}"));
    }
}
