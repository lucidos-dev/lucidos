pub const READ_FILE: &str = "read_file";
pub const WRITE_FILE: &str = "write_file";
pub const EDIT_FILE: &str = "edit_file";
pub const LIST_FILES: &str = "list_files";
pub const GLOB_FILES: &str = "glob_files";
pub const GREP_FILES: &str = "grep_files";
pub const COPY_FILE: &str = "copy_file";
pub const DELETE_FILE: &str = "delete_file";

pub const RUN_PYTHON: &str = "run_python";
pub const RUN_PYTHON_BACKGROUND: &str = "run_python_background";
pub const RUN_BASH: &str = "run_bash";
pub const RUN_BASH_BACKGROUND: &str = "run_bash_background";
pub const BASH_OUTPUT: &str = "bash_output";
pub const BASH_KILL: &str = "bash_kill";

pub const BROWSER_OPEN: &str = "browser_open";
pub const BROWSER_EXTRACT: &str = "browser_extract";
pub const BROWSER_CLICK: &str = "browser_click";
pub const BROWSER_TYPE: &str = "browser_type";
pub const BROWSER_EVAL: &str = "browser_eval";
pub const BROWSER_SCREENSHOT: &str = "browser_screenshot";
pub const BROWSER_CLOSE: &str = "browser_close";
pub const BROWSER_FORGET_LOGIN: &str = "browser_forget_login";
pub const BROWSER_CLEAR_DATA: &str = "browser_clear_data";

pub const WEB_SEARCH: &str = "web_search";
pub const FETCH_NEWS: &str = "fetch_news";
pub const HTTP_REQUEST: &str = "http_request";
pub const PROXY_REQUEST: &str = "proxy_request";
pub const RELOAD_PROXY_MODULES: &str = "reload_proxy_modules";

pub const SEND_EMAIL: &str = "send_email";
pub const READ_EMAILS: &str = "read_emails";
pub const READ_EMAIL: &str = "read_email";
pub const CONFIGURE_EMAIL: &str = "configure_email";
pub const SAVE_EMAIL_ATTACHMENT: &str = "save_email_attachment";

pub const IMPORT_FILE: &str = "import_file";
pub const GIT_CLONE: &str = "git_clone";

pub const TRIGGERS: &str = "triggers";
pub const CREATE_TRIGGER: &str = "create_trigger";
pub const LIST_TRIGGERS: &str = "list_triggers";
pub const UPDATE_TRIGGER: &str = "update_trigger";
pub const DELETE_TRIGGER: &str = "delete_trigger";
pub const PAUSE_TRIGGER: &str = "pause_trigger";
pub const RESUME_TRIGGER: &str = "resume_trigger";
pub const RUN_TRIGGER: &str = "run_trigger";

pub const TRIGGER_GROUPS: &str = "trigger_groups";
pub const LIST_TRIGGER_GROUPS: &str = "list_trigger_groups";
pub const CREATE_TRIGGER_GROUP: &str = "create_trigger_group";
pub const RENAME_TRIGGER_GROUP: &str = "rename_trigger_group";
pub const REORDER_TRIGGER_GROUPS: &str = "reorder_trigger_groups";
pub const DELETE_TRIGGER_GROUP: &str = "delete_trigger_group";

pub const PREFERENCES: &str = "preferences";
pub const SET_PREFERENCE: &str = "set_preference";
pub const GET_PREFERENCES: &str = "get_preferences";
pub const GET_BACKUP_STATUS: &str = "get_backup_status";
pub const ENV_VARS: &str = "env_vars";
pub const WIDGETS: &str = "widgets";
pub const SET_ENVIRONMENT_VARIABLE: &str = "set_environment_variable";

pub const REQUEST_CREDENTIAL: &str = "request_credential";
pub const CONNECT_OAUTH_ACCOUNT: &str = "connect_oauth_account";

pub const CREATE_APP: &str = "create_app";
pub const LIST_APPS: &str = "list_apps";
pub const EXECUTE_INTENT: &str = "execute_intent";
pub const LOAD_KNOWHOW: &str = "load_knowhow";
pub const UNLOAD_KNOWHOW: &str = "unload_knowhow";

pub const REFRESH_APP: &str = "refresh_app";
pub const CAPTURE_APP: &str = "capture_app";

pub const RUN_CODING_AGENT: &str = "run_coding_agent";
pub const RUN_CLAUDE_LEGACY: &str = "run_claude";
pub const RUN_THREAD: &str = "run_thread";
pub const FOLLOW_UP_CHILD_THREAD: &str = "follow_up_child_thread";

pub const MEMORY: &str = "memory";
pub const CORRECT_MEMORY: &str = "correct_memory";
pub const CORRECT_MEMORY_BY_ID: &str = "correct_memory_by_id";
pub const SEARCH_MEMORY: &str = "search_memory";
pub const MEMORY_SOURCE: &str = "memory_source";

pub const RECALL: &str = "recall";
pub const RECALL_ZOOM: &str = "recall_zoom";
pub const RECALL_FIND: &str = "recall_find";
pub const RECALL_SEARCH: &str = "recall_search";
pub const RECALL_DATE: &str = "recall_date";

pub const EVENTS: &str = "events";
pub const EMIT_EVENT: &str = "emit_event";
pub const QUERY_EVENTS: &str = "query_events";
pub const COUNT_EVENTS: &str = "count_events";
pub const LIST_EVENT_TYPES: &str = "list_event_types";

pub const THREADS: &str = "threads";
pub const LIST_THREADS: &str = "list_threads";
pub const COUNT_THREADS: &str = "count_threads";
pub const SEARCH_THREADS: &str = "search_threads";
pub const LIST_DRAFTS: &str = "list_drafts";
pub const SUBMIT_SAVED_DRAFT: &str = "submit_saved_draft";
pub const LIST_HELD_MESSAGES: &str = "list_held_messages";
pub const DETACH_CHILD_THREAD: &str = "detach_child_thread";
pub const ARCHIVE_THREAD: &str = "archive_thread";
pub const SWITCH_CACHE_KEEP_ALIVE: &str = "switch_cache_keep_alive";
pub const SET_CONTEXT_CEILING: &str = "set_context_ceiling";
pub const TRIAGE_THREADS: &str = "triage_threads";
pub const APPLY_THREAD_TRIAGE: &str = "apply_thread_triage";

pub const CHANGES: &str = "changes";
pub const LIST_CHANGES: &str = "list_changes";
pub const APPLY_CHANGE: &str = "apply_change";
pub const APPLY_WHEN_SETTLED: &str = "apply_when_settled";
pub const APPLY_AS_THEY_SETTLE: &str = "apply_as_they_settle";
pub const CANCEL_STANDING_APPLY: &str = "cancel_standing_apply";
pub const SET_ASIDE_CHANGE: &str = "set_aside_change";
pub const BRING_BACK_CHANGE: &str = "bring_back_change";

pub const THREAD_QUEUE: &str = "thread_queue";
pub const LIST_THREAD_QUEUE: &str = "list_thread_queue";
pub const UPDATE_THREAD_QUEUE_POLICY: &str = "update_thread_queue_policy";

pub const TODO_WRITE: &str = "todo_write";

pub const SEND_NOTIFICATION: &str = "send_notification";
pub const NOTIFICATIONS: &str = "notifications";
pub const READ_NOTIFICATIONS: &str = "read_notifications";
pub const NAVIGATE_UI: &str = "navigate_ui";
pub const ASK_USER_QUESTION: &str = "ask_user_question";
pub const AWAIT_EVENT: &str = "await_event";
pub const LIST_EVENT_WAITS: &str = "list_event_waits";
pub const CANCEL_EVENT_WAIT: &str = "cancel_event_wait";
pub const REACT: &str = "react";
pub const REQUEST_READ: &str = "request_read";
pub const EXPECT_WAKE: &str = "expect_wake";
pub const WAKE_PARENT: &str = "wake_parent";
pub const TURN_END_DECISIONS: &[&str] = &[REQUEST_READ, WAKE_PARENT, EXPECT_WAKE];

pub const JUDGE: &str = "judge";

pub const GENERATE_IMAGE: &str = "generate_image";
pub const SAVE_THREAD_IMAGE: &str = "save_thread_image";
pub const VIEW_IMAGE: &str = "view_image";

pub const MCP: &str = "mcp";
pub const SETUP_MCP_SERVER: &str = "setup_mcp_server";
pub const LIST_MCP_SERVERS: &str = "list_mcp_servers";
pub const START_MCP_SERVER: &str = "start_mcp_server";
pub const STOP_MCP_SERVER: &str = "stop_mcp_server";
pub const ENABLE_MCP_SERVER: &str = "enable_mcp_server";
pub const DISABLE_MCP_SERVER: &str = "disable_mcp_server";
pub const REMOVE_MCP_SERVER: &str = "remove_mcp_server";

pub const MANAGE_REPOSITORIES: &str = "manage_repositories";

// INVARIANT: Plugins — grouped `plugins` tool (install/register_marketplace/check_updates/
// update/uninstall) from the capability parity manifest; the flat per-verb names
// below stay as back-compat aliases that dispatch to the same handler.
pub const PLUGINS: &str = "plugins";
pub const INSTALL_PLUGIN: &str = "install_plugin";
pub const REGISTER_PLUGIN_MARKETPLACE: &str = "register_plugin_marketplace";
pub const CHECK_PLUGIN_UPDATES: &str = "check_plugin_updates";
pub const UPDATE_PLUGIN: &str = "update_plugin";
pub const UNINSTALL_PLUGIN: &str = "uninstall_plugin";

pub const KNOWHOW_TOOLS: [&str; 2] = [LOAD_KNOWHOW, UNLOAD_KNOWHOW];

pub fn parse_mcp_tool_name(name: &str) -> Option<(String, String)> {
    let rest = name.strip_prefix("mcp__")?;
    let (server_id, tool_name) = rest.split_once("__")?;
    if server_id.is_empty() || tool_name.is_empty() {
        return None;
    }
    Some((server_id.to_string(), tool_name.to_string()))
}
