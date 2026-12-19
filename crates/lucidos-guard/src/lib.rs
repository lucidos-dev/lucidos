#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_core;

pub use async_trait::async_trait;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    pub use lucidos_core::test_support::*;

    pub async fn setup_test_db() -> (sqlx::PgPool, String) {
        crate::core::secret_store::key_store::install_test_key_store();
        lucidos_core::test_support::setup_test_db().await
    }
}
pub mod core {
    pub use lucidos_content::core::*;
    pub use lucidos_content::core::{
        base_path, credentials, data_prefixes, secret_store, technical_literacy,
    };
    pub use lucidos_core::core::*;
}
pub use lucidos_core::{
    gateway_auth, libc, log, log_legacy, log_line, log_stamp, lucidos_gateway_constants,
    lucidos_local_token, module_label, paths, ports, typed_log_line,
};
pub use lucidos_llm::llm;

pub mod runtime {
    pub use lucidos_core::core::agent_sandbox;
    pub use lucidos_core::core::temp_dirs;
    pub use lucidos_core::ports::guard::{
        canonicalize_standard_file_tool, CanonicalTool, GuardToolRegistry, FILE_TOOL_NO_BROAD,
    };
    pub use lucidos_core::runtime::process_group as spawn_env;
    #[cfg(any(test, feature = "test-support"))]
    pub use lucidos_core::runtime::stub_executable;
    pub use lucidos_core::runtime::*;

    #[cfg(test)]
    mod agent_sandbox_boundary_tests {
        use crate::runtime::agent_sandbox::Sandbox;
        use lucidos_agent_sandbox::Policy;

        #[cfg(unix)]
        #[tokio::test]
        #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
        async fn workspace_carve_out_cannot_follow_links_before_or_after_a_grant() {
            use crate::engine::command_guard::{self, CommandSite, TrustedHeads};
            let scratch = tempfile::tempdir().unwrap();
            let gateway = scratch.path().join("gateway");
            let workspace = gateway.join("workspaces/demo");
            let private = scratch.path().join("private");
            for dir in [&workspace, &gateway.join("config"), &private] {
                std::fs::create_dir_all(dir).unwrap();
            }
            std::fs::write(gateway.join("config/key"), "hidden").unwrap();
            std::fs::write(private.join("key"), "hidden").unwrap();
            let policy = Policy {
                hidden: vec![gateway.clone(), private.clone()],
                open_within_hidden: vec![gateway.join("workspaces")],
                ..Default::default()
            };
            let sandbox = Sandbox::enforced_for_test(policy);
            let paths = command_guard::SecretPaths::for_sandbox(&sandbox, &workspace);
            for granted in [false, true] {
                for (name, target) in [
                    ("gateway-link", gateway.join("config")),
                    ("private-link", private.clone()),
                ] {
                    let link = workspace.join(format!("{name}-{granted}"));
                    std::os::unix::fs::symlink(target, &link).unwrap();
                    let file = link.join("key");
                    let command = format!("cat '{}'", file.display());
                    assert_eq!(
                        command_guard::grant_covers_command_with_paths(
                            "Bash",
                            &command,
                            CommandSite::TextOnly { root: None },
                            &TrustedHeads::NONE,
                            &paths,
                            |_| granted
                        ),
                        granted
                    );
                    let output = sandbox
                        .command("/bin/cat")
                        .unwrap()
                        .arg(&file)
                        .output()
                        .await
                        .unwrap();
                    assert!(
                        !output.status.success(),
                        "a link escaped the executing sandbox"
                    );
                    assert!(output.stdout.is_empty());
                }
            }
        }
    }
}

pub mod scheduler {
    pub use lucidos_core::ports::notifications;
    pub mod user_tasks {
        pub use lucidos_core::engine::trigger_context::current_trigger_id;
        pub use lucidos_core::ports::scheduler::{
            run_command_grants, run_program_grants, BlockedRunAllow, TriggerGrantScope,
            TRIGGER_DEFINITION,
        };
    }
}

pub mod triggers {
    pub use lucidos_core::ports::scheduler::triggers::*;
}

pub mod engine;
pub mod mcp;
pub mod service;
#[cfg(test)]
pub(crate) mod test_host;

pub type SharedHost = std::sync::Arc<dyn lucidos_core::ports::guard::GuardHost>;
