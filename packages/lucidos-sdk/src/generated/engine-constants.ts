// AUTO-GENERATED. Do not edit by hand.
// Regenerate: ./scripts/codegen.sh
//
// Source of truth: the engine constant each export names, under
// crates/lucidos-engine/src.

/** `VERSION` in `../../lucidos-gateway-stamp/src/workspace_client.rs`. */
export const WORKSPACE_CLIENT_VERSION = 6;

/** `MIN_SUPPORTED_VERSION` in `../../lucidos-gateway-stamp/src/workspace_client.rs`. */
export const WORKSPACE_CLIENT_MIN_SUPPORTED_VERSION = 5;

/** `ENGINE` in `../../lucidos-gateway-stamp/src/workspace_client.rs`. */
export const WORKSPACE_CLIENT_ENGINE_CAPABILITIES = ["workspace-api-v1"] as const;

/** `SIGIL` in `../../lucidos-gateway-constants/src/lib.rs`. */
export const GATEWAY_SIGIL = "~";

/** `CLIENT_LOG_MAX_BATCH` in `../../lucidos-diagnostic-log/src/client.rs`. */
export const CLIENT_LOG_MAX_BATCH = 100;

/** `SSE_KEEPALIVE_INTERVAL` in `api/history.rs`. */
export const SSE_KEEPALIVE_INTERVAL_MS = 30000;

/** `SSE_KEEPALIVE_EVENT` in `api/history.rs`. */
export const SSE_KEEPALIVE_EVENT = "keepalive";

/** `WIDGET_PARAMS_MAX_BYTES` in `engine/widgets.rs`. */
export const WIDGET_PARAMS_MAX_BYTES = 2048;

/** `WidgetSize::ALL` in `core/apps.rs`. */
export const WIDGET_SIZES = ["small", "medium", "large", "tall", "xl"] as const;

/** `LivenessState::ALL` in `engine/thread_liveness.rs`. */
export const LIVENESS_STATES = ["working", "quiet", "waiting_for_user_answer", "paused", "failed", "queued", "held", "stalled", "waiting", "idle"] as const;

/** `MAX_IDS` in `api/threads/archive_all.rs`. */
export const ARCHIVE_ALL_MAX_IDS = 2000;

/** `SAME_FAMILY` in `engine/thread_triage/archive_all.rs`. */
export const ARCHIVE_ALL_SAME_FAMILY = "same_family";

/** `PINNED_SUB_THREAD` in `engine/thread_triage/archive_all.rs`. */
export const ARCHIVE_ALL_PINNED_SUB_THREAD = "pinned_sub_thread";

/** `SIDE_QUESTION_TIMEOUT` in `engine/agent_session/side_question.rs`. */
export const SIDE_QUESTION_TIMEOUT_MS = 120000;

/** `CLIENT_WAIT_SECS` in `api/proxy_timeout.rs`. */
export const PROXY_CLIENT_WAIT_SECS = 660;

/** `DATA_MUTATION_RESPONSE_DEADLINE` in `../../lucidos-gateway-constants/src/lib.rs`. */
export const DATA_MUTATION_RESPONSE_DEADLINE_MS = 60000;

/** `HEADER_DEVICE_ID` in `core/subprocess_origin.rs`. */
export const HEADER_DEVICE_ID = "x-lucidos-device-id";

/** `QUERY_SOCKET_TICKET` in `core/subprocess_origin.rs`. */
export const QUERY_SOCKET_TICKET = "ticket";

/** `DISABLED_REASON` in `engine/terminal/lifecycle.rs`. */
export const TERMINAL_DISABLED_REASON = "terminal-disabled";

/** `INPUT_FRAME_BYTES` in `engine/terminal/input.rs`. */
export const TERMINAL_INPUT_FRAME_BYTES = 65536;

/** `INPUT_QUEUE_BYTES` in `engine/terminal/input.rs`. */
export const TERMINAL_INPUT_QUEUE_BYTES = 1048576;

/** `BUSY_REASON` in `engine/terminal/suggestion.rs`. */
export const TERMINAL_BUSY_REASON = "terminal-busy";

/** `MEMORY_MODULE_WHILE_UNSET` in `core/preference_catalog.rs`. */
export const MEMORY_MODULE_WHILE_UNSET = "classic" as const;

/** `SERVED_SDK_DIR` in `codegen_inputs.rs`. */
export const SERVED_SDK_DIR = "sdk";

/** `SOURCE_COMMIT_FILE` in `codegen_inputs.rs`. */
export const SOURCE_COMMIT_FILE = "source-commit";

/** `TURN_RUNNING_REASON` in `engine/chat/rung.rs`. */
export const TURN_RUNNING_REASON = "turn-running";

/** `FAILED_BATCH_REFUSAL_PREFIX` in `engine/ports/landing.rs`. */
export const FAILED_BATCH_REFUSAL_PREFIX = "This landing batch failed: ";

/** `LANDED_BATCH_REFUSAL` in `engine/ports/landing.rs`. */
export const LANDED_BATCH_REFUSAL = "This landing batch landed. Start a new coding-agent thread for follow-up work.";

/** `GUARD_SHELLS` in `engine/command_guard.rs`. */
export const GUARD_SHELLS = ["sh", "bash", "zsh", "dash", "ksh", "ash"] as const;

/** `BENIGN_PREFIX_WORDS` in `engine/command_guard.rs`. */
export const BENIGN_PREFIX_WORDS = ["sudo", "env", "command", "time", "nice", "builtin", "exec", "\\"] as const;

/** `GRANTS_NOTHING_HEADS` in `engine/command_guard.rs`. */
export const GRANTS_NOTHING_HEADS = ["sh", "bash", "zsh", "dash", "ksh", "ash", "arch", "nohup", "setsid", "caffeinate", "ionice", "stdbuf", "unbuffer", "eatmydata", "doas", "pkexec", "fakeroot", "unshare", "nsenter", "proot", "systemd-run", "strace", "ltrace", "dtruss", "watch", "parallel", "xargs", "busybox", "toybox", "gstdbuf", "gnice", "gxargs", "gionice", "timeout", "gtimeout", "chroot", "setarch", "taskset", "chrt", "su", "runuser", "script", "flock", "sudo", "env", "command", "time", "nice", "builtin", "exec", "\\", "eval", "source", "."] as const;

/** `MAX_SHELL_LAYERS` in `engine/command_guard.rs`. */
export const MAX_SHELL_LAYERS = 4;

/** `USER_CLICKED_CONTINUE_REASON` in `engine/agent_recovery/helpers.rs`. */
export const USER_CLICKED_CONTINUE_REASON = "user_clicked_continue";

/** `AUTO_RECOVERY_AFTER_HANG_REASON` in `engine/agent_recovery/helpers.rs`. */
export const AUTO_RECOVERY_AFTER_HANG_REASON = "auto_recovery_after_hang";

/** `AUTO_RESUME_AFTER_SWITCH_REASON` in `engine/agent_recovery/helpers.rs`. */
export const AUTO_RESUME_AFTER_SWITCH_REASON = "auto_resume_after_switch";

/** `AUTO_RESUME_AFTER_API_ERROR_REASON` in `engine/agent_recovery/helpers.rs`. */
export const AUTO_RESUME_AFTER_API_ERROR_REASON = "auto_resume_after_api_error";

/** `ENGINE_RESTART_INTERRUPT_REASON` in `engine/agent_recovery/helpers.rs`. */
export const ENGINE_RESTART_INTERRUPT_REASON = "engine_restart_interrupt";

/** `HARDEN_REQUESTED_REASON` in `engine/agent_recovery/helpers.rs`. */
export const HARDEN_REQUESTED_REASON = "harden_requested";

/** `PLAN_REQUESTED_REASON` in `engine/agent_recovery/helpers.rs`. */
export const PLAN_REQUESTED_REASON = "plan_requested";

/** `BUILD_REQUESTED_REASON` in `engine/agent_recovery/helpers.rs`. */
export const BUILD_REQUESTED_REASON = "build_requested";

/** `HANDOFF_REQUESTED_REASON` in `engine/agent_recovery/helpers.rs`. */
export const HANDOFF_REQUESTED_REASON = "handoff_requested";

/** `REPORTS_REQUESTED_REASON` in `engine/agent_recovery/helpers.rs`. */
export const REPORTS_REQUESTED_REASON = "reports_requested";

/** `LANE_MODEL_RETRY_REASON` in `engine/agent_recovery/helpers.rs`. */
export const LANE_MODEL_RETRY_REASON = "lane_model_retry";

/** `EFFORT_RESTART_REASON` in `engine/agent_recovery/helpers.rs`. */
export const EFFORT_RESTART_REASON = "effort_restart";

/** `PERMISSION_CARD_ANSWERED_REASON` in `engine/agent_recovery/helpers.rs`. */
export const PERMISSION_CARD_ANSWERED_REASON = "permission_card_answered";

/** `KEEP_ALIVE_IDLE_REASON` in `engine/thread_events/event_impl.rs`. */
export const KEEP_ALIVE_IDLE_REASON = "cache_keep_alive";

/** `KEEP_ALIVE_ENDING_EVENT_TYPES` in `engine/thread_events/event_impl.rs`. */
export const KEEP_ALIVE_ENDING_EVENT_TYPES = ["UserQuestionAsked", "CodingAgentPermissionRequest"] as const;

/** `ThreadEvent::QUESTION_OVERTAKEN_EVENT_TYPES` in `engine/thread_events/event_impl.rs`. */
export const QUESTION_OVERTAKEN_EVENT_TYPES = ["ResponseAborted", "ResponseCanceled", "ResponseFailed", "CodingAgentIdled", "CodingAgentTextStreamed", "CodingAgentToolCalled", "CodingAgentPromptSent", "TextStreamed", "ThoughtStreamed", "ToolCalled", "ToolResult"] as const;

/** `Action::ENGINE_STEPS` in `../../lucidos-events/src/engine/thread_events/permission/action.rs`. */
export const ENGINE_STEP_ACTIONS = ["harden","set-plan-marker","build-approved-plan","hand-off","read-waiting-reports"] as const;

/** `FALLBACK_TITLE_MAX_CHARS` in `../../lucidos-store/src/core/store/threads/mod.rs`. */
export const FALLBACK_TITLE_MAX_CHARS = 40;

/** `ROOT_THREAD_ROLE_ALIASES` in `../../lucidos-core/src/core/event_subscription/mod.rs`. */
export const ROOT_THREAD_ROLE_ALIASES = [["WorkItemDriverTaken","RootThreadDriverTaken"],["WorkItemDriverReleased","RootThreadDriverReleased"],["WorkItemGateEscalated","RootThreadGateEscalated"],["WorkItemWatched","RootThreadWatched"],["WorkItemUnwatched","RootThreadUnwatched"]] as const;

/** `TYPESAFE_API_KEY_ENV` in `llm/judgment/endpoint.rs`. */
export const TYPESAFE_API_KEY_ENV = "TYPESAFE_API_KEY";

/** `TYPESAFE_CREDENTIAL_SERVICE` in `llm/judgment/endpoint.rs`. */
export const TYPESAFE_CREDENTIAL_SERVICE = "typesafe";

/** `CLOUDFLARE_WORKERS_AI_CREDENTIAL_SERVICE` in `llm/judgment/endpoint.rs`. */
export const CLOUDFLARE_WORKERS_AI_CREDENTIAL_SERVICE = "cloudflare-workers-ai";

/** `SYSTEM_ONE_CUSTOM_CREDENTIAL_SERVICE` in `llm/judgment/endpoint.rs`. */
export const SYSTEM_ONE_CUSTOM_CREDENTIAL_SERVICE = "system-one-custom";

/** `CLOUDFLARE_ACCOUNTS_PREFIX` in `llm/judgment/endpoint.rs`. */
export const CLOUDFLARE_ACCOUNTS_PREFIX = "https://api.cloudflare.com/client/v4/accounts/";

/** `OPENROUTER_JEV_MODEL` in `llm/judgment/endpoint.rs`. */
export const OPENROUTER_JEV_MODEL = "~typesafe/jev-latest";

/** `SystemOneEndpoint::id` in `llm/judgment/endpoint.rs`. */
export const SYSTEM_ONE_ENDPOINT_IDS = ["jev", "openrouter", "clef", "clef-flash", "openai", "custom"] as const;

/** `WAKE_DECISION_DEFAULT` in `llm/judgment/select.rs`. */
export const WAKE_DECISION_DEFAULT_ENDPOINT = "openai";

/** `EntryKind::as_str` in `engine/summary_tree/log.rs`. */
export const ENTRY_KINDS = ["prompt (human)", "prompt (agent)", "prompt (engine)", "response", "call", "result", "report", "turn", "artifact"] as const;

/** `PresenceOutcome::BY_STRENGTH` in `api/presence_pong.rs`. */
export const PRESENCE_OUTCOMES_BY_STRENGTH = ["shown", "auto_read", "silenced", "not_shown"] as const;

/** `SECTIONS` in `voice/sections.rs`. */
export const VOICE_RESIDENT_SECTIONS = [
  { id: "who-and-where", title: "Who you are talking to, and when" },
  { id: "this-thread", title: "This conversation" },
  { id: "workspace-shape", title: "What this workspace has" },
] as const;
