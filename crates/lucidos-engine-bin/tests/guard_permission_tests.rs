//! Permission tests of `lucidos-guard` that need its `test-support` items.

#[path = "guard_permission_tests/agent_permission.rs"]
mod agent_permission;
#[path = "guard_permission_tests/agent_prompts.rs"]
mod agent_prompts;
#[path = "guard_permission_tests/command_permission.rs"]
mod command_permission;
#[path = "guard_permission_tests/mcp_permission.rs"]
mod mcp_permission;
