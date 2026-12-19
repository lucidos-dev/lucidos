pub use super::*;

mod tests {
    use super::*;
    use crate::runtime::agent_driver::StubAgentDriver;
    use lucidos_core::runtime::{McpSignInTrigger, PermissionModel, SignInKind};

    fn stub_driver(id: &str) -> Arc<dyn CodingAgentDriver> {
        Arc::new(StubAgentDriver::new(id))
    }

    #[test]
    fn new_rejects_empty_duplicate_and_missing_legacy_default() {
        let default_id = AgentId::new("stub-agent").unwrap();
        assert!(AgentRegistry::new(Vec::new(), default_id.clone()).is_err());

        let dup = AgentRegistry::new(
            vec![stub_driver("stub-agent"), stub_driver("stub-agent")],
            default_id.clone(),
        );
        assert!(dup.is_err());

        let missing_default = AgentRegistry::new(
            vec![stub_driver("stub-agent")],
            AgentId::new("other-agent").unwrap(),
        );
        assert!(missing_default.is_err());
    }

    #[test]
    fn registry_preserves_order_and_resolves_by_id_and_str() {
        let alpha = AgentId::new("alpha-agent").unwrap();
        let beta = AgentId::new("beta-agent").unwrap();
        let registry = AgentRegistry::new(
            vec![
                Arc::new(
                    StubAgentDriver::new("alpha-agent")
                        .with_legacy_branch_prefixes(&["alpha-legacy/"])
                        .with_mutating_gate_exempt_routes(&["/alpha/call"]),
                ),
                Arc::new(
                    StubAgentDriver::new("beta-agent").with_capabilities(AgentCapabilities {
                        sign_in_kind: SignInKind::McpOnly,
                        mcp_sign_in_trigger: McpSignInTrigger::OnToolCall,
                        supports_managed_install: true,
                        permission_model: PermissionModel::GateExtension,
                        ..AgentCapabilities::default()
                    }),
                ),
            ],
            alpha.clone(),
        )
        .expect("valid registry");

        assert_eq!(registry.len(), 2);
        assert!(!registry.is_empty());
        assert_eq!(registry.legacy_default_id(), &alpha);
        assert_eq!(
            registry.ids().map(AgentId::as_str).collect::<Vec<_>>(),
            vec!["alpha-agent", "beta-agent"]
        );
        assert!(registry.contains(&alpha));
        assert!(registry.contains_str("beta-agent"));
        assert!(!registry.contains_str("gamma-agent"));
        assert_eq!(
            registry
                .get(&beta)
                .map(|d| d.capabilities().supports_managed_install),
            Some(true)
        );
        assert_eq!(
            registry.capabilities(&beta).map(|c| c.sign_in_kind),
            Some(SignInKind::McpOnly)
        );

        assert_eq!(registry.parse_stored(None), Ok(alpha.clone()));
        assert_eq!(registry.parse_stored(Some("beta-agent")), Ok(beta));
        assert!(registry.parse_stored(Some("")).is_err());
        assert!(registry.parse_stored(Some("gamma-agent")).is_err());

        assert!(registry.is_legacy_branch("alpha-legacy/fix-1"));
        assert!(!registry.is_legacy_branch("beta-legacy/fix-1"));
        assert_eq!(registry.mutating_gate_exempt_routes(), vec!["/alpha/call"]);
    }

    #[test]
    fn registry_delegates_protected_paths_tool_canonicalization_broad_grants_and_allowed_tools() {
        use crate::runtime::agent_driver::CanonicalTool;

        let alpha = AgentId::new("alpha-agent").unwrap();
        let beta = AgentId::new("beta-agent").unwrap();
        let registry = AgentRegistry::new(
            vec![
                Arc::new(
                    StubAgentDriver::new("alpha-agent")
                        .with_protected_path_markers(&[".alpha/", ".shared/"])
                        .with_allowed_tools_renderer(|grants| {
                            Some(format!("alpha-base,{}", grants.join(",")))
                        }),
                ),
                Arc::new(
                    StubAgentDriver::new("beta-agent")
                        .with_protected_path_markers(&[".shared/", ".beta/"])
                        .with_tool_canonicalizer(|raw| match raw {
                            "exec_shell" => CanonicalTool::Command {
                                persisted_name: "Bash",
                                auto_allow_safe_without_opt_in: true,
                            },
                            "patch_files" => CanonicalTool::MultiFilePatch,
                            _ => CanonicalTool::Other,
                        })
                        .with_broad_grant_policy(|tool| tool != "custom_no_broad"),
                ),
            ],
            alpha.clone(),
        )
        .expect("valid registry");

        assert_eq!(
            registry.protected_path_markers(),
            vec![".git/", ".alpha/", ".shared/", ".beta/"]
        );
        assert_eq!(
            registry.canonicalize_tool_name("exec_shell"),
            CanonicalTool::Command {
                persisted_name: "Bash",
                auto_allow_safe_without_opt_in: true,
            }
        );
        assert_eq!(
            registry.canonicalize_tool_name("patch_files"),
            CanonicalTool::MultiFilePatch
        );
        assert!(!registry.allows_broad_grant("custom_no_broad"));
        assert!(registry.allows_broad_grant("WebFetch"));
        assert_eq!(
            registry.render_allowed_tools(&alpha, vec!["WebFetch".into()]),
            Some("alpha-base,WebFetch".to_string())
        );
        assert_eq!(
            registry.render_allowed_tools(&beta, vec!["WebFetch".into()]),
            None
        );
    }

    #[test]
    fn new_rejects_driver_with_colliding_preference_key() {
        use crate::core::preference_catalog::{
            PrefAccess, PrefDefault, PrefScope, PrefSideEffect, PrefValue,
        };

        static COLLIDING: PrefSpec = PrefSpec {
            key: crate::core::prefs::CODING_AGENT_DEFAULT.key(),
            label: "Duplicate",
            access: PrefAccess::Agent,
            scope: PrefScope::Global,
            value: PrefValue::Text,
            default: PrefDefault::Unset("none"),
            description: "Collides with core catalog.",
            side_effect: PrefSideEffect::None,
        };

        let alpha = AgentId::new("alpha-agent").unwrap();
        let err = AgentRegistry::new(
            vec![Arc::new(
                StubAgentDriver::new("alpha-agent").with_pref_specs(vec![&COLLIDING]),
            )],
            alpha,
        )
        .err()
        .expect("colliding pref key must fail registry construction");
        assert!(
            err.contains(crate::core::prefs::CODING_AGENT_DEFAULT.key()),
            "{err}"
        );
    }

    #[test]
    fn builtin_capabilities_report_mid_turn_queueing() {
        let registry = AgentRegistry::test_builtin();
        assert!(
            registry
                .capabilities(&CodingAgent::ClaudeCode.agent_id())
                .unwrap()
                .supports_mid_turn_queueing
        );
        assert!(
            registry
                .capabilities(&CodingAgent::Pi.agent_id())
                .unwrap()
                .supports_mid_turn_queueing
        );
        assert!(
            !registry
                .capabilities(&CodingAgent::Codex.agent_id())
                .unwrap()
                .supports_mid_turn_queueing
        );
    }

    #[test]
    fn parse_agent_and_stored_helpers_round_trip_registered_agents() {
        let registry = AgentRegistry::test_builtin();
        assert_eq!(
            registry.parse_agent("claude-code"),
            Some(CodingAgent::ClaudeCode)
        );
        assert_eq!(registry.parse_agent("claude_code"), None);
        assert_eq!(registry.parse_agent("codex"), Some(CodingAgent::Codex));
        assert_eq!(registry.parse_agent("pi"), Some(CodingAgent::Pi));
        assert_eq!(registry.parse_agent("copilot"), Some(CodingAgent::Copilot));
        assert_eq!(registry.parse_agent("unknown"), None);

        assert_eq!(
            registry.parse_stored_agent(None),
            Ok(CodingAgent::ClaudeCode)
        );
        assert_eq!(
            registry.parse_stored_agent(Some("codex")),
            Ok(CodingAgent::Codex)
        );
        assert_eq!(
            registry.parse_stored_agent(Some("copilot")),
            Ok(CodingAgent::Copilot)
        );
        assert!(registry.parse_stored_agent(Some("unknown")).is_err());

        assert_eq!(registry.default_coding_agent(), CodingAgent::ClaudeCode);
        assert_eq!(
            registry.registered_coding_agents(),
            vec![
                CodingAgent::ClaudeCode,
                CodingAgent::Codex,
                CodingAgent::Pi,
                CodingAgent::Copilot,
            ]
        );
    }
}
