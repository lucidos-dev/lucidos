//! INVARIANT: Coding picks must survive validation exactly; tolerant runtime defaults are
//! not permission to replace an explicit choice in saved owner content.

use super::SavedDraftSnapshot;
use crate::core::coding_agent::AgentId;
use crate::engine::thread_events::CodingAgent;

pub trait CodingSelectionValidator: Send + Sync {
    fn validate_model(
        &self,
        agent: &AgentId,
        model: Option<&str>,
    ) -> Result<Option<String>, String>;

    fn validate_effort(
        &self,
        agent: &AgentId,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String>;

    // INVARIANT: Temporary bridge until draft selection stores `AgentId`
    // (`docs/temporary-measures.md`, "CodingAgent enum-to-AgentRegistry
    // migration bridge").
    fn parse_stored_backend(&self, value: Option<&str>) -> Result<CodingAgent, String>;

    fn parse_backend(&self, value: &str) -> Option<CodingAgent>;
}

#[derive(Debug, PartialEq, Eq)]
pub struct ResolvedCodingSelection {
    pub backend: CodingAgent,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl SavedDraftSnapshot {
    pub fn resolve_coding_selection(
        &self,
        bound_backend: Option<CodingAgent>,
        default_backend: CodingAgent,
        validator: &dyn CodingSelectionValidator,
    ) -> Result<ResolvedCodingSelection, Box<dyn std::error::Error + Send + Sync>> {
        let pick = self.selection();
        if bound_backend.is_some_and(|bound| pick.coding_agent.is_some_and(|pick| pick != bound)) {
            return Err("draft_coding_backend_locked".into());
        }
        let backend = bound_backend
            .or(pick.coding_agent)
            .unwrap_or(default_backend);
        let agent_id = backend.agent_id();
        let model = validator
            .validate_model(&agent_id, pick.cc_model.as_deref())
            .map_err(|e| format!("draft_coding_model_unsupported: {e}"))?;
        let effort = validator
            .validate_effort(
                &agent_id,
                model.as_deref(),
                pick.cc_reasoning_effort.as_deref(),
            )
            .map_err(|e| format!("draft_coding_effort_unsupported: {e}"))?;
        if model != pick.cc_model || effort != pick.cc_reasoning_effort {
            return Err("draft_coding_settings_changed".into());
        }
        Ok(ResolvedCodingSelection {
            backend,
            model,
            effort,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_events::llm::coding_agent_models::{
        validate_effort_against, validate_model_against, CcMenuOption,
    };
    use serde_json::json;

    struct TestValidator;

    fn opt(value: &str) -> CcMenuOption {
        CcMenuOption {
            value: value.to_string(),
            resolved_model: None,
            moving_alias: false,
            label: value.to_string(),
            description: String::new(),
            supported_models: None,
            context_window: None,
            reasoning_efforts: None,
            default_effort: None,
            offered: true,
        }
    }

    impl CodingSelectionValidator for TestValidator {
        fn validate_model(
            &self,
            agent: &AgentId,
            model: Option<&str>,
        ) -> Result<Option<String>, String> {
            let models: Vec<CcMenuOption> = match agent.as_str() {
                "pi" => vec![opt("model-a")],
                _ => vec![opt("default"), opt("model-a")],
            };
            validate_model_against(agent.as_str(), model, &models)
        }

        fn validate_effort(
            &self,
            agent: &AgentId,
            model: Option<&str>,
            effort: Option<&str>,
        ) -> Result<Option<String>, String> {
            let models: Vec<CcMenuOption> = match agent.as_str() {
                "pi" => vec![opt("model-a")],
                _ => vec![opt("default"), opt("model-a")],
            };
            let efforts = vec![opt("low"), opt("medium"), opt("high")];
            validate_effort_against(agent.as_str(), model, effort, &models, &efforts)
        }

        fn parse_stored_backend(&self, value: Option<&str>) -> Result<CodingAgent, String> {
            CodingAgent::parse_stored(value)
        }

        fn parse_backend(&self, value: &str) -> Option<CodingAgent> {
            CodingAgent::parse(value)
        }
    }

    fn snapshot(selection: serde_json::Value) -> SavedDraftSnapshot {
        SavedDraftSnapshot::try_from(crate::core::draft_submission::SavedDraftRow::new(
            0,
            (
                0,
                0,
                "saved".into(),
                json!([]),
                Some("claude_code".into()),
                Some(selection),
                json!([]),
            ),
        ))
        .unwrap()
    }

    #[test]
    fn explicit_default_model_stays_explicit() {
        for backend in [CodingAgent::ClaudeCode, CodingAgent::Codex] {
            let resolved = snapshot(json!({"ccModel":"default"}))
                .resolve_coding_selection(None, backend, &TestValidator)
                .unwrap();
            assert_eq!(resolved.model.as_deref(), Some("default"));
            assert_eq!(resolved.effort, None);
        }
    }

    #[test]
    fn agent_refuses_a_default_model_it_does_not_offer() {
        let error = snapshot(json!({"ccModel":"default"}))
            .resolve_coding_selection(None, CodingAgent::Pi, &TestValidator)
            .unwrap_err();
        assert!(error
            .to_string()
            .starts_with("draft_coding_model_unsupported"));
    }

    #[test]
    fn unset_coding_overrides_stay_unset_on_all_backends() {
        for backend in CodingAgent::ALL {
            for selection in [json!({}), json!({"ccModel":null,"ccReasoningEffort":null})] {
                assert_eq!(
                    snapshot(selection)
                        .resolve_coding_selection(None, backend, &TestValidator)
                        .unwrap(),
                    ResolvedCodingSelection {
                        backend,
                        model: None,
                        effort: None
                    }
                );
            }
        }
    }

    #[test]
    fn active_backend_binding_wins_over_default_but_refuses_conflicting_pick() {
        let draft = snapshot(json!({}));
        assert_eq!(
            draft
                .resolve_coding_selection(
                    Some(CodingAgent::Codex),
                    CodingAgent::ClaudeCode,
                    &TestValidator,
                )
                .unwrap()
                .backend,
            CodingAgent::Codex
        );
        assert!(snapshot(json!({"codingAgent":"claude-code"}))
            .resolve_coding_selection(
                Some(CodingAgent::Codex),
                CodingAgent::ClaudeCode,
                &TestValidator,
            )
            .is_err());
        assert_eq!(
            snapshot(json!({"codingAgent":"codex"}))
                .resolve_coding_selection(None, CodingAgent::ClaudeCode, &TestValidator)
                .unwrap()
                .backend,
            CodingAgent::Codex
        );
    }

    #[test]
    fn explicit_coding_choices_are_never_trimmed_or_discarded() {
        for backend in CodingAgent::ALL {
            for selection in [
                json!({"ccModel":""}),
                json!({"ccModel":" default "}),
                json!({"ccModel":"not-a-model"}),
                json!({"ccReasoningEffort":""}),
                json!({"ccReasoningEffort":" high "}),
                json!({"ccReasoningEffort":"not-an-effort"}),
            ] {
                assert!(
                    snapshot(selection.clone())
                        .resolve_coding_selection(None, backend, &TestValidator)
                        .is_err(),
                    "{backend:?}: {selection}"
                );
            }
        }
    }
}
