use crate::llm::provider::ToolDefinition;
use crate::llm::tool_names as tn;
use serde_json::json;

const NAVIGATE_TARGETS: &[&str] = &[
    "dashboard",
    "files",
    "apps",
    "app-store",
    "plugins",
    "triggers",
    "thread-queue",
    "changes",
    "notifications",
    "settings",
    "app",
    "file",
    "trigger",
    "thread",
    "new-app",
    "new-trigger",
    "new-chat",
    "url",
];

pub use lucidos_events::llm::NAVIGABLE_SETTINGS_VIEWS;

pub(super) const DEVICE_ARG_DESCRIPTION: &str =
    "A Known devices id. Omit for the user's last used device.";

pub(super) fn get_navigate_ui_tool(caps: &crate::llm::ToolCapabilities) -> ToolDefinition {
    let mut coding_agent_prop = json!({
        "type": "string",
        "description": "'new-chat' only."
    });
    if !caps.coding_agents.is_empty() {
        coding_agent_prop["enum"] = json!(caps.coding_agents);
    }
    ToolDefinition {
        name: tn::NAVIGATE_UI.to_string(),
        description: "Navigate the Lucidos UI to a panel, app, file, thread, or creation form, when the user asks to open, show, or go to something.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "target": {
                    "type": "string",
                    "enum": NAVIGATE_TARGETS,
                    "description": "Most values need nothing else. Companion args: 'app' takes app_id, 'file' file_path, 'trigger' and 'thread' id, 'settings' settings_view, 'url' url. 'app-store' is the Plugins panel."
                },
                "settings_view": {
                    "type": "string",
                    "enum": NAVIGABLE_SETTINGS_VIEWS,
                    "description": "Only with target 'settings'; omitting it lands on the Settings home list. Non-obvious: 'models' also holds the current chat model, 'permissions' the command guard, 'coding-agents' binary paths and repositories, 'accounts' credentials and OAuth, 'access' remote reach, 'appearance' theme, font and scale, 'system-overview' versions and restart, 'updates' updates and installs."
                },
                "app_id": {
                    "type": "string",
                    "description": "Required when target is 'app'."
                },
                "fragment": {
                    "type": "string",
                    "description": "Inside the target. 'app': arrives as location.hash, which it routes on. 'settings': a row, e.g. 'xai'. Pass it whenever you name one."
                },
                "file_path": {
                    "type": "string",
                    "description": "Required for 'file'. Path with its directory prefix (e.g. 'artifacts/notes.md'). In a registered repository clone: 'repo:<name or id>:file:<path>' at HEAD; 'file#<ref>' in place of 'file' for a branch, tag or sha."
                },
                "line": {
                    "type": "integer",
                    "description": "1-based line; 'file' only. The preview scrolls to it and switches a rendered file to source view. Pass it whenever you cite a line."
                },
                "line_end": {
                    "type": "integer",
                    "description": "Last line of the range, inclusive. Omit to highlight only 'line'. 'file' only."
                },
                "id": {
                    "type": "string",
                    "description": "Required when target is 'thread' or 'trigger'."
                },
                "url": {
                    "type": "string",
                    "description": "Required when target is 'url'."
                },
                "event_id": {
                    "type": "string",
                    "description": "Event uuid inside the thread to scroll to and pulse on land. 'thread' only."
                },
                "prompt": {
                    "type": "string",
                    "description": "Draft text for the compose box. 'new-chat' only."
                },
                "coding_agent": coding_agent_prop,
                "folder": {
                    "type": "string",
                    "description": "Repository name or id, or `data/apps/<id>`. 'new-chat' only."
                },
                "device": {
                    "type": "string",
                    "description": DEVICE_ARG_DESCRIPTION
                }
            },
            "required": ["target"]
        }),
    }
}

pub(super) fn navigate_ui_tools(caps: &crate::llm::ToolCapabilities) -> Vec<ToolDefinition> {
    vec![get_navigate_ui_tool(caps)]
}

pub(super) fn git_clone_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: tn::GIT_CLONE.to_string(),
            description: "Clone a git repository. You must choose where it lands, there is no default: '.lucidos/tmp/<name>/' for inspect-then-discard work (ephemeral, gitignored), 'data/artifacts/imported/<name>/' for a persistent git-tracked dependency, which needs the user ASKED first. Over 500 files or 100 MB is refused for artifacts/imported/: extract only what the app needs, or move the dataset to ~/.lucidos/data/<name>/ (system-knowhow/best-practices rule 8).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "Repository URL, https or ssh form."
                    },
                    "branch": {
                        "type": "string",
                        "description": "Branch to clone (defaults to the default branch)."
                    },
                    "destination": {
                        "type": "string",
                        "description": "REQUIRED: one of the two prefixes above. A bare name is rejected, so data/artifacts/ cannot bloat silently."
                    },
                    "include_patterns": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Globs to include, e.g. ['*.py', 'src/**/*.rs']."
                    },
                    "exclude_patterns": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Globs to exclude, e.g. ['node_modules/**']."
                    }
                },
                "required": ["url", "destination"]
            }),
        },
    ]
}

pub(super) fn backup_status_tools() -> Vec<ToolDefinition> {
    vec![ToolDefinition {
        name: tn::GET_BACKUP_STATUS.to_string(),
        description: "Read the workspace's backup status: schedule (user's timezone) and next run, provider and retention, the last run and its duration, recent history, and whether backups are stale. Read-only: change the schedule, provider and retention with set_preference (backup_schedule, backup_provider, backup_retention), and restore from the workspace picker.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {}
        }),
    }]
}

fn oauth_endpoint_props(prefix: &str) -> serde_json::Map<String, serde_json::Value> {
    let text = |body: &str| json!({ "type": "string", "description": format!("{prefix}{body}") });
    [
        ("auth_url", text("From the knowhow; pre-fills the modal.")),
        ("token_url", text("From that knowhow.")),
        (
            "userinfo_url",
            text("Without one the account reports no email."),
        ),
        (
            "userinfo_method",
            json!({
                "type": "string",
                "enum": ["GET", "POST"],
                "description": format!("{prefix}GET unless the knowhow's row says POST."),
            }),
        ),
        (
            "authorize_params",
            text("Extra authorize-URL params, key=value&key=value, from the knowhow."),
        ),
        (
            "redirect_uri",
            text("Omit for the default loopback URI; the knowhow lists the rest."),
        ),
    ]
    .into_iter()
    .map(|(name, schema)| (name.to_string(), schema))
    .collect()
}

fn with_oauth_endpoints(properties: serde_json::Value, prefix: &str) -> serde_json::Value {
    let mut merged = oauth_endpoint_props(prefix);
    if let serde_json::Value::Object(own) = properties {
        merged.extend(own);
    }
    serde_json::Value::Object(merged)
}

pub(super) fn request_credential_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: tn::REQUEST_CREDENTIAL.to_string(),
            description: "Collect a credential securely outside chat/events. Wait for each request to resolve. Configured builtin provider keys use proxy_request instead; non-token auth or hosts outside that proxy's base proceed.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": with_oauth_endpoints(json!({
                    "service_name": {
                        "type": "string",
                        "description": "Service name. For oauth_client use the bare provider name; auth_type identifies app registrations."
                    },
                    "prompt": {
                        "type": "string",
                        "description": "Shown in the modal, including where to find the credential."
                    },
                    "base_urls": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Every destination host (API and git hosts differ). Required except for secret. Missing hosts widen the existing credential, never duplicate it."
                    },
                    "auth_type": {
                        "type": "string",
                        "enum": crate::core::AuthType::agent_requestable_values(),
                        "description": "Default api_key; password sends Basic auth via proxy. secret has no host and serves approved engine handshakes. For oauth_client, load_knowhow('system-knowhow/oauth-providers') and pass endpoints. Authorize with connect_oauth_account; prefer it for setup too."
                    },
                    "env_var_name": {
                        "type": "string",
                        "description": "Migration alias only; never injected. [A-Z_][A-Z0-9_]*, non-engine name, single-value auth only."
                    }
                }), "oauth_client: "),
                // INVARIANT: `base_urls` is required for every type but `secret`, which is
                // sent nowhere. A JSON Schema cannot say that, so the handler
                // enforces it and names the type in its refusal.
                "required": ["service_name", "prompt", "auth_type"]
            }),
        },
    ]
}

pub(super) fn connect_oauth_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: tn::CONNECT_OAUTH_ACCOUNT.to_string(),
            description: "Connect an OAuth account so Lucidos can call an API on the user's behalf. With no client credentials it opens a credential modal. Wait for completed, then call again to authorize. The page opens on the USER'S DEVICE in the browser they configured, so tell them to complete it there. Provider and scopes alone suffice for a provider the registry knows, otherwise load_knowhow('system-knowhow/oauth-providers').".to_string(),
            parameters: json!({
                "type": "object",
                "properties": with_oauth_endpoints(json!({
                    "provider": {
                        "type": "string",
                        "description": "Provider name, e.g. 'google'. A distinct one ('ghealth' on Google's endpoints) keeps scopes apart. Named proxies take it as the apis.json oauth provider, URL calls as oauth_provider."
                    },
                    "scopes": {
                        "type": "string",
                        "description": "Space-separated scopes."
                    },
                    "base_url": {
                        "type": "string",
                        "description": "API base URL, pre-fills the modal."
                    }
                }), ""),
                "required": ["provider", "scopes"]
            }),
        },
    ]
}

pub(super) fn ask_user_question_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: tn::ASK_USER_QUESTION.to_string(),
            description: "Ask on a card and wait. Batch up to four dependent questions. Returns a JSON map from questions to chosen labels or typed answers.\n\nNEVER add an \"Other\", \"Something else\", or \"Let me type it\" option. There is no text-entry option. Picks return their labels. The user can type in the prompt textarea. Cancel dismisses the question. Actionable picks like \"None of these\" are still welcome.\n\nUse an event wait for pending work you can subscribe to.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "message": {
                        "type": "string",
                        "description": "Full Markdown reply above the first card. Include any answer, links, pictures or draft here."
                    },
                    "questions": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 4,
                        "description": "One card at a time, answered in order.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "question": {
                                    "type": "string",
                                    "description": "Nonempty Markdown in the user's language. Use short paragraphs or a list, with the question last."
                                },
                                "options": {
                                    "type": "array",
                                    "maxItems": 4,
                                    "description": "Omit for free text, or include one actionable suggestion. Options are mutually exclusive unless `multiSelect`.",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "label": {
                                                "type": "string",
                                                "description": "Button text, 1 to 5 words, in the user's language."
                                            },
                                            "description": {
                                                "type": "string",
                                                "description": "Optional inline markdown under the label: a one-line explanation, this option's own picture `![A](artifacts/a.png)`, or a widget embed `![A](app:<id>?params={…})`."
                                            },
                                            "emits": {
                                                "type": "object",
                                                "description": "Record this domain event if a verified device picks the option.",
                                                "properties": {
                                                    "event_type": { "type": "string" },
                                                    "payload": { "type": "object", "additionalProperties": true },
                                                    "ref_event_id": { "type": "string", "format": "uuid" },
                                                    "digest": { "type": "string" }
                                                },
                                                "required": ["event_type", "payload"]
                                            },
                                            "quiet": {
                                                "type": "boolean",
                                                "description": "Ends turn with no work (\"Not now\"); requires quiet_reply."
                                            },
                                            "quiet_reply": {
                                                "type": "string",
                                                "description": "Required when quiet is true (and only then): fixed reply shown when picked."
                                            }
                                        },
                                        "required": ["label"]
                                    }
                                },
                                "multiSelect": {
                                    "type": "boolean",
                                    "description": "Allow several picks. Default false."
                                }
                            },
                            "required": ["question"]
                        }
                    }
                },
                "required": ["questions"]
            }),
        },
    ]
}

/// One clause here is a **temporary measure**: "Saying you will re-subscribe is
/// not re-subscribing" carries no system fact and exists only to pre-empt a
/// recurring model mistake on this tool. Registered in `docs/temporary-measures.md` § "\"Narrating it
/// does not do it\" on an event-wait re-arm", alongside its twin in
/// `engine::event_wait::WAIT_SPENT_NOTICE`. Everything else in the description
/// states real properties of the tool.
pub(super) fn await_event_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: tn::AWAIT_EVENT.to_string(),
            description: format!("Subscribe to Lucidos state instead of polling it: a thread you did not spawn finishing, a change proposed, a trigger firing, a backup finishing, a domain event. The engine re-opens this thread with a NEW turn when a match arrives, or on `timeout_secs`.\n\nIT WATCHES FORWARD ONLY, so if the thing might already be in the past, still check state before subscribing. What you do NOT have to worry about is the race between that check and this call: a match from the few minutes just before it is named in the result with its age. READ THAT PART and act on it in THIS turn, because it is a report, not a delivery.\n\nMATCHING IS WORKSPACE-WIDE, so any thread's `ChildThreadCompleted` is a real wait whoever spawned it: name it with a `child_thread_id` condition, plus `ChildReportFiled`. NOT YOUR OWN CHILD'S: it reports here on its own, so a wait duplicates it.\n\nTHE SUBSCRIPTION IS SPENT once it delivers, so if you want the next one too, call this again before that turn ends. Saying you will re-subscribe is not re-subscribing. A user message is different: every subscription survives it untouched, so do not register those again.\n\nAfter {} subscriptions in {} minutes without a user reply the next call is refused, so never promise to watch \"forever\".", crate::core::event_subscription::limits::MAX_RECENT_SUBSCRIPTIONS, crate::core::event_subscription::limits::RECENT_SUBSCRIPTION_WINDOW_SECS / 60),
            parameters: json!({
                "type": "object",
                "properties": {
                    "on": {
                        "type": "array",
                        "minItems": 1,
                        "description": "SubThreadCardOpened watches sub-threads and reports open cards at arming.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "event_type": {
                                    "type": "string",
                                    "description": "PascalCase past tense: a thread event (`ChangeProposed`, `CodingAgentIdled`, `ChildThreadCompleted`, …), a persisted system event (`BackupCompleted`, `TriggerCompleted`, …), or a domain event this workspace emits. Refused: streaming events, the `EventWait*` family, and transient frames that write no event row (`BackupProgress`)."
                                },
                                "condition": {
                                    "type": "object",
                                    "description": "Optional filter on THIS entry. A key is a FIELD PATH, so dots read one level down (`workflow_run.event`) and a missing path is null. A value for equality, or an operator object (`$eq`, `$ne`, `$lt`, `$lte`, `$gt`, `$gte`, `$in`, `$nin`, `$regex`). `$or` takes a list of conditions. The event's OWN payload fields, plus `thread_id`, which scopes ANY thread event to one thread: `CodingAgentIdled` with `{\"thread_id\": \"<uuid>\"}` is one session finishing."
                                }
                            },
                            "required": ["event_type"]
                        }
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": crate::core::event_subscription::limits::MAX_TIMEOUT_SECS,
                        "description": "REQUIRED. Seconds before giving up; there is no unbounded wait. Add margin: expiring early costs one turn, expiring late costs the whole wait."
                    },
                    "reason": {
                        "type": "string",
                        "description": "REQUIRED. What you await, as a short noun phrase in the user's language; shown after 'Waiting for'."
                    }
                },
                "required": ["on", "timeout_secs", "reason"]
            }),
        },
    ]
}

/// INVARIANT: The other two verbs on a thread's own subscriptions: read them, and stand
/// them down. Siblings of `await_event`, which arms them.
///
/// Both are scoped to the calling thread and take no thread id, so an agent
/// cannot read or end another thread's subscriptions. See
/// `engine::event_wait::agent_surface` for why each exists.
pub(super) fn event_wait_agent_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: tn::LIST_EVENT_WAITS.to_string(),
            description: "List this thread's active subscriptions, including IDs, conditions, reasons and deadlines. Pass wait_id and after from a card report for its next page.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "wait_id": {"type": "string"},
                    "after": {"type": "integer", "minimum": 0}
                },
                "required": []
            }),
        },
        ToolDefinition {
            name: tn::CANCEL_EVENT_WAIT.to_string(),
            description: "Stand down a subscription this thread armed with `await_event`: one by `wait_id`, the ones watching an event type with `on`, or all with `all: true`. THIS IS HOW YOU STOP WATCHING, and one you leave live re-opens this thread later whatever you told the user. Stopping is silent, so carry straight on in this turn. Pass exactly one argument.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "wait_id": {
                        "type": "string",
                        "description": "The subscription to stop, from `list_event_waits`. Omit when passing `on` or `all`."
                    },
                    "on": {
                        "type": "string",
                        "description": "Stop the ones watching this event type, no id needed. Use it over `all` when you got the answer about one thing and are still waiting on others."
                    },
                    "all": {
                        "type": "boolean",
                        "description": "Stop every live subscription on this thread. Prefer `wait_id` or `on` when only some of them are meant."
                    }
                },
                "required": []
            }),
        },
    ]
}

pub(super) fn react_tools() -> Vec<ToolDefinition> {
    vec![ToolDefinition {
        name: tn::REACT.into(),
        description: "React to the current human message with one emoji. A lone reaction ends your turn. Answer a reaction in text.".into(),
        parameters: json!({"type":"object", "properties":{"emoji":{"type":"string"}}, "required":["emoji"], "additionalProperties":false}),
    }]
}

pub const READ_ARG: &str = "read";

pub(super) fn request_read_tools() -> Vec<ToolDefinition> {
    vec![ToolDefinition {
        name: tn::REQUEST_READ.to_string(),
        description: "Decide if this reply belongs in Review. read: true for a standalone answer, lookup, report, or info to act on outside this thread (no continuation here), or when they asked to read it later — NEVER in an interactive thread when a way forward remains (an unresolved error, design, analysis, audit, proposed fixes, recommendations, or next steps): use ask_user_question instead. read: false for acknowledgements, ready or applied changes, kickoffs or progress. Trigger runs: false for routine reports or after a notification, except for failures it omitted. The engine judges a trigger run's yes. Skip when using ask_user_question. This sends no notification.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                (READ_ARG): {
                    "type": "boolean",
                    "description": "Whether the user should read this reply."
                }
            },
            "required": [READ_ARG]
        }),
    }]
}

pub const EXPECT_WAKE_MINUTES_ARG: &str = "minutes";
pub const EXPECT_WAKE_REASON_ARG: &str = "reason";

pub(super) fn expect_wake_tools() -> Vec<ToolDefinition> {
    vec![ToolDefinition {
        name: tn::EXPECT_WAKE.to_string(),
        description: "When this thread will next wake: the earliest event wait or child thread you leave pending. Call it before ending a turn that leaves one, beside your read decision. The await_event result shows how long past waits like it lasted. A later call replaces it.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                (EXPECT_WAKE_MINUTES_ARG): {
                    "type": "number",
                    "description": "Minutes from now until you expect to wake."
                },
                (EXPECT_WAKE_REASON_ARG): {
                    "type": "string",
                    "description": "What you wait for, and why it should come by then."
                }
            },
            "required": [EXPECT_WAKE_MINUTES_ARG, EXPECT_WAKE_REASON_ARG]
        }),
    }]
}

pub const WAKE_ARG: &str = "wake";

pub fn wake_parent_tool() -> ToolDefinition {
    ToolDefinition {
        name: tn::WAKE_PARENT.to_string(),
        description: "Your wake decision on this turn's report to your parent thread, when sure. wake: true when your parent must act on it now: it waits for this result to take a next step, combine results, retry, or decide something only it can. wake: false when the report only informs: the user reads your findings here, and your parent reads the report on its next turn. A failure always wakes it. Unsure, skip it: Lucidos decides, and a doubt wakes.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                (WAKE_ARG): {
                    "type": "boolean",
                    "description": "Whether your parent thread must act on this turn's report now."
                }
            },
            "required": [WAKE_ARG]
        }),
    }
}

pub(super) fn todo_write_tools(caps: &crate::llm::ToolCapabilities) -> Vec<ToolDefinition> {
    if caps.context_mode {
        return Vec::new();
    }
    let parameters = json!({
        "type": "object",
        "properties": {
            // INVARIANT: `todos` is required to write and meaningless to read, which no
            // JSON Schema can say. So it is absent from `required` below and
            // the handler enforces it, naming `read` in the refusal. Same
            // shape as `request_credential`'s `base_urls`.
            "action": {
                "type": "string",
                "enum": ["write", "read"],
                "description": "Default `write`, which replaces the list and needs `todos`. `read` answers with the current list and changes nothing."
            },
            "todos": {
                "type": "array",
                "description": "The whole new list. `[]` clears. Required to write.",
                "items": {
                    "type": "object",
                    "properties": {
                        "content": {
                            "type": "string",
                            "description": "Imperative form (\"Run tests\")."
                        },
                        "active_form": {
                            "type": "string",
                            "description": "Present-continuous form, shown while in_progress (\"Running tests\")."
                        },
                        "status": {
                            "type": "string",
                            "enum": ["pending", "in_progress", "completed"],
                            "description": "At most ONE item may be `in_progress`."
                        }
                    },
                    "required": ["content", "active_form", "status"]
                }
            }
        },
        "required": []
    });

    vec![ToolDefinition {
        name: tn::TODO_WRITE.to_string(),
        description: "Maintain your todo list: a per-thread, user-visible list of items you are working through during a response, rendered in the prompt bar. Replace-whole-list, so every call carries the ENTIRE new list; `[]` clears it. Max 50 items, at most ONE `in_progress`. EVERY CALL ANSWERS WITH THE RESULTING LIST, as the user sees it. AT RESPONSE END the engine settles every unfinished item: `waiting` if you hold an event wait or a live child thread still owes you a report, else `abandoned`. Work you finish after a settle still shows `abandoned` until you write the list again, so re-read it with `action: \"read\"` before telling the user where a plan stands.".to_string(),
        parameters,
    }]
}

#[cfg(test)]
mod oauth_endpoint_tests {
    use super::*;

    fn only_tool(mut tools: Vec<ToolDefinition>) -> ToolDefinition {
        assert_eq!(tools.len(), 1);
        tools.remove(0)
    }

    #[test]
    fn both_oauth_tools_read_the_same_endpoint_block() {
        let request = only_tool(request_credential_tools());
        let connect = only_tool(connect_oauth_tools());
        for name in [
            "auth_url",
            "token_url",
            "userinfo_url",
            "userinfo_method",
            "authorize_params",
            "redirect_uri",
        ] {
            let requested = request.parameters["properties"][name]["description"]
                .as_str()
                .unwrap_or_else(|| panic!("request_credential dropped {name}"));
            let connected = connect.parameters["properties"][name]["description"]
                .as_str()
                .unwrap_or_else(|| panic!("connect_oauth_account dropped {name}"));
            assert_eq!(
                requested.strip_prefix("oauth_client: "),
                Some(connected),
                "{name} must read the same on both tools"
            );
        }
        assert!(
            request.parameters["properties"]["authorize_params"]["description"]
                .as_str()
                .is_some_and(|d| d.contains("key=value")),
            "the wire format the model needs must reach both paths"
        );
    }
}

pub mod navigate_targets_codegen {
    use super::*;
    use crate::core::codegen::REGENERATE;

    fn push_const(out: &mut String, const_name: &str, type_name: &str, values: &[&str]) {
        out.push_str(&format!("export const {} = [\n", const_name));
        for v in values {
            out.push_str(&format!("  '{}',\n", v));
        }
        out.push_str("] as const;\n");
        out.push_str(&format!(
            "export type {} = (typeof {})[number];\n",
            type_name, const_name
        ));
    }

    pub fn render_with_agents(coding_agents: &[&str]) -> String {
        let mut out = String::new();
        out.push_str(
            "// AUTO-GENERATED by crates/lucidos-engine/src/llm/tools/misc.rs. Do not edit by hand.\n",
        );
        out.push_str(&format!("// Regenerate: {REGENERATE}\n"));
        out.push_str("//\n");
        out.push_str(
            "// Source of truth for the `navigate_ui` contract: the `NAVIGATE_TARGETS` and\n",
        );
        out.push_str(
            "// `NAVIGABLE_SETTINGS_VIEWS` consts in that Rust file. The SDK `NavigateUi` type\n",
        );
        out.push_str(
            "// derives from this file, so the LLM tool schema and the SDK can never drift.\n\n",
        );
        push_const(
            &mut out,
            "NAVIGATE_TARGETS",
            "NavigateTarget",
            NAVIGATE_TARGETS,
        );
        out.push('\n');
        push_const(
            &mut out,
            "SETTINGS_VIEW_TARGETS",
            "SettingsViewTarget",
            NAVIGABLE_SETTINGS_VIEWS,
        );
        out.push('\n');
        push_const(
            &mut out,
            "CODING_AGENT_TARGETS",
            "CodingAgentTarget",
            coding_agents,
        );
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn tool_schema_enums_match_consts() {
            let caps = crate::llm::ToolCapabilities {
                coding_agents: crate::engine::thread_events::CodingAgent::WIRE_VALUES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                ..Default::default()
            };
            let tool = get_navigate_ui_tool(&caps);
            let props = &tool.parameters["properties"];
            assert_eq!(
                props["target"]["enum"],
                serde_json::json!(NAVIGATE_TARGETS),
                "navigate_ui target enum drifted from NAVIGATE_TARGETS"
            );
            assert_eq!(
                props["settings_view"]["enum"],
                serde_json::json!(NAVIGABLE_SETTINGS_VIEWS),
                "navigate_ui settings_view enum drifted from NAVIGABLE_SETTINGS_VIEWS"
            );
        }

        #[test]
        fn new_chat_destination_args_match_run_coding_agent() {
            let caps = crate::llm::ToolCapabilities {
                coding_agents: crate::engine::thread_events::CodingAgent::WIRE_VALUES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                ..Default::default()
            };
            let navigate = get_navigate_ui_tool(&caps);
            let spawn = crate::llm::tools::threads::spawn_tools(&caps)
                .into_iter()
                .find(|t| t.name == tn::RUN_CODING_AGENT)
                .expect("run_coding_agent is registered");
            let (nav, run) = (
                &navigate.parameters["properties"],
                &spawn.parameters["properties"],
            );
            assert_eq!(nav["coding_agent"]["enum"], run["coding_agent"]["enum"]);
            assert_eq!(nav["folder"]["type"], run["folder"]["type"]);
        }
    }
}
