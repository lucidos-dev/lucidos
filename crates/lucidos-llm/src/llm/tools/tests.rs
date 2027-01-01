use super::*;
use crate::llm::tool_names as tn;

#[test]
fn todo_write_is_in_chat_agent_default_tools() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let found = tools.iter().find(|t| t.name == tn::TODO_WRITE);
    assert!(
        found.is_some(),
        "todo_write must be registered in get_default_tools()",
    );
    let tool = found.unwrap();
    let todos_schema = tool
        .parameters
        .get("properties")
        .and_then(|v| v.get("todos"))
        .expect("todo_write schema must expose a `todos` array");
    assert_eq!(
        todos_schema.get("type").and_then(|v| v.as_str()),
        Some("array"),
        "todos must be an array",
    );
    let required = tool
        .parameters
        .get("required")
        .and_then(|v| v.as_array())
        .expect("todo_write schema must declare a required array, even an empty one");
    assert!(
        required.is_empty(),
        "nothing is schema-required, got: {:?}",
        required,
    );
    let actions = tool
        .parameters
        .get("properties")
        .and_then(|v| v.get("action"))
        .and_then(|v| v.get("enum"))
        .expect("todo_write schema must offer both actions");
    assert_eq!(actions, &serde_json::json!(["write", "read"]));
}

#[test]
fn plugins_grouped_tool_exposes_register_marketplace() {
    let tools = crate::capability_manifest::llm_tools();
    let tool = tools
        .iter()
        .find(|t| t.name == tn::PLUGINS)
        .expect("grouped `plugins` tool must be contributed by the manifest");

    let props = tool
        .parameters
        .get("properties")
        .expect("plugins tool must declare properties");
    let actions = props
        .get("action")
        .and_then(|a| a.get("enum"))
        .and_then(|v| v.as_array())
        .expect("plugins tool must declare an action enum");
    let action_names: Vec<&str> = actions.iter().filter_map(|v| v.as_str()).collect();
    assert!(
        action_names.contains(&"register_marketplace"),
        "plugins tool must expose register_marketplace action, got: {action_names:?}"
    );
    assert!(
        props.get("source").is_some(),
        "plugins tool must accept a `source` property"
    );

    let domain = crate::capability_manifest::domain_for_tool("register_plugin_marketplace")
        .expect("register_plugin_marketplace alias must resolve");
    assert_eq!(domain.name, "plugins");
}

#[test]
fn ask_user_question_tool_is_in_default_set() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let tool = tools
        .iter()
        .find(|t| t.name == tn::ASK_USER_QUESTION)
        .expect("ask_user_question must be in the default chat tool set");

    let props = tool
        .parameters
        .get("properties")
        .expect("schema must have properties");
    let questions = props
        .get("questions")
        .expect("schema must expose `questions` array (mirrors CC's AskUserQuestion)");
    assert_eq!(
        questions.get("type").and_then(|v| v.as_str()),
        Some("array"),
        "`questions` must be an array"
    );

    let required = tool
        .parameters
        .get("required")
        .and_then(|v| v.as_array())
        .expect("schema must have required array");
    let required_names: Vec<&str> = required.iter().filter_map(|v| v.as_str()).collect();
    assert!(
        required_names.contains(&"questions"),
        "`questions` must be required, got: {:?}",
        required_names
    );

    let message = props.get("message").expect("schema must expose `message`");
    assert_eq!(message.get("type").and_then(|v| v.as_str()), Some("string"));
    assert!(!required_names.contains(&"message"));
    let description = message["description"].as_str().unwrap_or_default();
    assert!(description.contains("pictures"), "{description}");
}

#[test]
fn ask_user_question_description_bans_a_text_entry_escape_option() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let desc = &tools
        .iter()
        .find(|t| t.name == tn::ASK_USER_QUESTION)
        .expect("ask_user_question must be in the default chat tool set")
        .description;

    for needle in [
        "NEVER add an \"Other\"",
        "no text-entry option",
        "prompt textarea",
        "Cancel dismisses the question",
    ] {
        assert!(
            desc.contains(needle),
            "description must ban the escape-hatch option and name the real escapes \
             (missing: {needle:?}):\n{desc}"
        );
    }
    assert!(
        !desc.contains("Always include an option that lets the user opt out"),
        "the opt-out instruction must be gone, it is what produced the button:\n{desc}"
    );
    assert!(
        desc.contains("None of these") && desc.contains("still welcome"),
        "description must keep a meaningful opt-out option legal:\n{desc}"
    );
}

#[test]
fn ask_user_question_per_question_schema() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let tool = tools
        .iter()
        .find(|t| t.name == tn::ASK_USER_QUESTION)
        .expect("ask_user_question must be in the default chat tool set");
    let item_schema = tool
        .parameters
        .get("properties")
        .and_then(|p| p.get("questions"))
        .and_then(|q| q.get("items"))
        .expect("`questions` must declare `items`");
    let item_props = item_schema
        .get("properties")
        .expect("each question item must have `properties`");
    for field in ["question", "options", "multiSelect"] {
        assert!(
            item_props.get(field).is_some(),
            "per-question schema missing `{field}`"
        );
    }
    assert!(
        item_props.get("header").is_none(),
        "`header` must stay out of the chat schema: the card never shows it, \
         and models sent it in place of `question`"
    );

    let item_required = item_schema
        .get("required")
        .and_then(|v| v.as_array())
        .expect("each question item must declare `required`");
    assert_eq!(item_required, &[serde_json::json!("question")]);
    let options = &item_props["options"];
    assert_eq!(options["minItems"].as_u64().unwrap_or(0), 0);
    assert_eq!(options["maxItems"], 4);
    let option_schema = options
        .get("items")
        .expect("`options` must declare `items`");
    let option_props = option_schema
        .get("properties")
        .expect("each option must have `properties`");
    for field in ["label", "description"] {
        assert!(
            option_props.get(field).is_some(),
            "option schema missing `{}` — QuestionCard reads both",
            field
        );
    }
    let option_required = option_schema
        .get("required")
        .and_then(|v| v.as_array())
        .expect("each option must declare `required`");
    let option_required_names: Vec<&str> =
        option_required.iter().filter_map(|v| v.as_str()).collect();
    assert!(
        option_required_names.contains(&"label"),
        "option `label` must be required, got: {:?}",
        option_required_names
    );
}

#[test]
fn run_python_states_its_hard_ceiling_and_the_escape_hatch() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let tool = tools
        .iter()
        .find(|t| t.name == tn::RUN_PYTHON)
        .expect("run_python must be in get_default_tools()");
    let desc = tool.description.as_str();

    assert!(
        desc.contains(&format!("{}s", super::MAX_TIMEOUT_SECS)),
        "the description must name the ceiling it enforces: {desc:?}"
    );
    assert!(
        desc.contains("run_python_background"),
        "the description must name the tool to use for longer work: {desc:?}"
    );
    let props = tool
        .parameters
        .get("properties")
        .expect("run_python must declare properties");
    assert!(
        props.get("timeout_secs").is_none(),
        "run_python's ceiling is fixed, so it must not advertise timeout_secs"
    );
}

#[test]
fn both_background_tools_require_a_description() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    for name in [tn::RUN_BASH_BACKGROUND, tn::RUN_PYTHON_BACKGROUND] {
        let tool = tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} must be in get_default_tools()"));
        assert_eq!(
            tool.parameters["properties"]["description"]["type"], "string",
            "{name} must accept a string `description`"
        );
        let required = tool.parameters["required"]
            .as_array()
            .unwrap_or_else(|| panic!("{name} must declare `required`"));
        assert!(
            required.iter().any(|v| v == "description"),
            "{name} must require `description`, got {required:?}"
        );
    }
}

#[test]
fn run_python_background_is_in_chat_agent_default_tools() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let tool = tools
        .iter()
        .find(|t| t.name == tn::RUN_PYTHON_BACKGROUND)
        .expect("run_python_background must be in get_default_tools()");

    let props = tool
        .parameters
        .get("properties")
        .expect("run_python_background must declare `properties`");
    let code = props
        .get("code")
        .expect("run_python_background must accept `code`");
    assert_eq!(
        code.get("type").and_then(|v| v.as_str()),
        Some("string"),
        "code must be a string"
    );
    assert!(
        props.get("packages").is_some(),
        "run_python_background must accept `packages`"
    );
    assert!(
        props.get("timeout_secs").is_some(),
        "run_python_background must accept `timeout_secs`"
    );

    let required = tool
        .parameters
        .get("required")
        .and_then(|v| v.as_array())
        .expect("run_python_background must declare `required`");
    let required_names: Vec<&str> = required.iter().filter_map(|v| v.as_str()).collect();
    assert!(
        required_names.contains(&"code"),
        "`code` must be required, got: {:?}",
        required_names
    );

    let desc = tool.description.as_str();
    assert!(
        desc.contains("background"),
        "description must mention 'background' so LLM picks vs run_python: {desc:?}"
    );
    assert!(
        desc.contains("task_id"),
        "description must mention task_id so LLM knows to drain: {desc:?}"
    );
    assert!(
        desc.contains("bash_output"),
        "description must reference bash_output as the drain tool: {desc:?}"
    );
}

#[test]
fn bash_output_schema_advertises_wait_secs_and_steers_away_from_sleep_poll() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let tool = tools
        .iter()
        .find(|t| t.name == tn::BASH_OUTPUT)
        .expect("bash_output must be in get_default_tools()");

    let props = tool
        .parameters
        .get("properties")
        .expect("bash_output must declare properties");
    let wait = props
        .get("wait_secs")
        .expect("bash_output must advertise the wait_secs param so the LLM stops sleep-polling");
    assert_eq!(
        wait.get("type").and_then(|v| v.as_str()),
        Some("integer"),
        "wait_secs must be an integer (clamped at the dispatcher)"
    );

    let required = tool
        .parameters
        .get("required")
        .and_then(|v| v.as_array())
        .expect("bash_output must declare required");
    let required_names: Vec<&str> = required.iter().filter_map(|v| v.as_str()).collect();
    assert!(
        !required_names.contains(&"wait_secs"),
        "wait_secs must remain optional, got: {:?}",
        required_names
    );

    let desc = tool.description.as_str();
    assert!(
        desc.contains("wait_secs"),
        "description must reference wait_secs by name so the LLM finds it: {desc:?}"
    );
    assert!(
        desc.contains("time.sleep"),
        "description must explicitly warn against the time.sleep poll antipattern: {desc:?}"
    );
    assert!(
        desc.contains("run_python"),
        "description must name run_python as the wrong place to poll: {desc:?}"
    );

    assert!(
        desc.contains("finished=true"),
        "description must name the finished=true terminal shape: {desc:?}"
    );
    assert!(
        desc.contains("STOP polling"),
        "description must still tell the agent to stop at finished=true: {desc:?}"
    );
}

#[test]
fn ask_user_question_schema_parses_with_cc_parser() {
    use crate::engine::question_parsing::parse_ask_user_question_inputs;
    let sample = serde_json::json!({
        "questions": [
            {
                "question": "Which approach should I take?",
                "options": [
                    { "label": "Approach A", "description": "fast" },
                    { "label": "Approach B" }
                ],
                "multiSelect": false
            }
        ]
    });
    let parsed = parse_ask_user_question_inputs(&sample).unwrap();
    assert_eq!(
        parsed.len(),
        1,
        "single question round-trip; got: {:?}",
        parsed
    );
    assert_eq!(parsed[0].question, "Which approach should I take?");
    assert_eq!(parsed[0].options.len(), 2);
    assert_eq!(parsed[0].options[0].label, "Approach A");
    assert_eq!(parsed[0].options[0].description.as_deref(), Some("fast"));
    assert_eq!(parsed[0].options[1].label, "Approach B");
    assert!(parsed[0].options[1].description.is_none());
    assert!(!parsed[0].multi_select);
}

#[test]
fn ask_user_question_parser_accepts_free_text_cards() {
    use crate::engine::question_parsing::parse_ask_user_question_inputs;
    use serde_json::json;

    for (question, expected_options) in [
        (json!({"question": "What name should I use?"}), 0),
        (
            json!({"question": "What name should I use?", "options": []}),
            0,
        ),
        (
            json!({"question": "What name should I use?", "options": [{"label": "Use the default"}]}),
            1,
        ),
    ] {
        let parsed = parse_ask_user_question_inputs(&json!({"questions": [question]})).unwrap();
        assert_eq!(parsed[0].question, "What name should I use?");
        assert_eq!(parsed[0].options.len(), expected_options);
    }
}

#[test]
fn ask_user_question_schema_puts_an_option_picture_on_its_option() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let tool = tools
        .iter()
        .find(|t| t.name == tn::ASK_USER_QUESTION)
        .expect("ask_user_question must be in the default chat tool set");
    let schema_text = |pointer: &str| {
        tool.parameters
            .pointer(pointer)
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("schema must describe {pointer}"))
            .to_string()
    };
    let option_desc = schema_text(
        "/properties/questions/items/properties/options/items/properties/description/description",
    );
    assert!(
        option_desc.contains("this option's own picture") && option_desc.contains("!["),
        "an option's description must invite that option's picture: {option_desc:?}"
    );
}

#[test]
fn send_notification_schema_tap_documents_object_shape() {
    let tool = get_notification_tool();
    let tap_schema = tool
        .parameters
        .get("properties")
        .and_then(|p| p.get("tap"))
        .expect("send_notification schema must expose `tap`");
    assert_eq!(
        tap_schema.get("type").and_then(|v| v.as_str()),
        Some("object"),
        "tap must be advertised as an object, not a string"
    );
    let desc = tap_schema
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    for kind in ["modal", "navigate"] {
        assert!(
            desc.contains(kind),
            "tap description must mention the `{}` kind so the LLM knows it's valid: got {}",
            kind,
            desc
        );
    }
    assert!(
        !desc.contains("\"none\""),
        "tap description must NOT advertise the retired `none` kind: got {desc}"
    );
}

#[test]
fn send_notification_description_explains_active_device_gets_toast_not_push() {
    let desc = get_notification_tool().description;
    assert!(
        desc.contains("toast"),
        "description must mention the in-app toast surface: {desc:?}"
    );
    assert!(
        desc.contains("suppressed"),
        "description must explain OS push suppression: {desc:?}"
    );
    assert!(
        desc.contains("check your device for the push"),
        "description must warn against telling an active user to check for a push: {desc:?}"
    );
}

#[test]
fn tap_modal_round_trips_as_kind_object() {
    use crate::engine::thread_events::notification::Tap;

    let serialized = serde_json::to_value(Tap::Modal).expect("serialize");
    assert_eq!(serialized, serde_json::json!({"kind": "modal"}));

    let parsed: Tap = serde_json::from_value(serde_json::json!({"kind": "modal"})).expect("parse");
    assert_eq!(parsed, Tap::Modal);
}

#[test]
fn tap_legacy_none_coerces_to_modal() {
    use crate::engine::thread_events::notification::Tap;

    let parsed: Tap = serde_json::from_value(serde_json::json!({"kind": "none"})).expect("parse");
    assert_eq!(parsed, Tap::Modal);
    assert_eq!(
        serde_json::to_value(&parsed).expect("serialize"),
        serde_json::json!({"kind": "modal"})
    );
}

#[test]
fn changes_grouped_tool_exposes_list_and_apply() {
    let tools = crate::capability_manifest::llm_tools();
    let tool = tools
        .iter()
        .find(|t| t.name == tn::CHANGES)
        .expect("grouped `changes` tool must be contributed by the manifest");

    let props = tool
        .parameters
        .get("properties")
        .expect("changes tool must declare properties");
    let action_names: Vec<&str> = props
        .get("action")
        .and_then(|a| a.get("enum"))
        .and_then(|v| v.as_array())
        .expect("changes tool must declare an action enum")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(
        action_names,
        vec![
            "list",
            "apply",
            "apply_when_settled",
            "apply_as_they_settle",
            "cancel_standing_apply",
            "set_aside",
            "bring_back"
        ]
    );
    let change_id = props
        .get("change_id")
        .expect("changes tool must expose a `change_id` property for apply");
    assert_eq!(
        change_id.get("type").and_then(|v| v.as_str()),
        Some("string"),
        "change_id must be a string"
    );

    for alias in [
        tn::LIST_CHANGES,
        tn::APPLY_CHANGE,
        tn::APPLY_WHEN_SETTLED,
        tn::APPLY_AS_THEY_SETTLE,
        tn::CANCEL_STANDING_APPLY,
    ] {
        let domain = crate::capability_manifest::domain_for_tool(alias)
            .unwrap_or_else(|| panic!("alias {alias} must resolve"));
        assert_eq!(domain.name, "changes");
    }
}

#[test]
fn consolidated_flat_tools_are_not_advertised() {
    let default_tools = get_default_tools(&ToolCapabilities::all_open());
    let default_names: Vec<&str> = default_tools.iter().map(|t| t.name.as_str()).collect();
    let grouped_names: Vec<String> = crate::capability_manifest::llm_tools()
        .iter()
        .map(|t| t.name.clone())
        .collect();

    for flat in [
        tn::EMIT_EVENT,
        tn::QUERY_EVENTS,
        tn::COUNT_EVENTS,
        tn::LIST_CHANGES,
        tn::APPLY_CHANGE,
        tn::LIST_THREAD_QUEUE,
        tn::UPDATE_THREAD_QUEUE_POLICY,
        tn::CORRECT_MEMORY,
        tn::CORRECT_MEMORY_BY_ID,
        tn::LIST_THREADS,
        tn::COUNT_THREADS,
        tn::SET_ENVIRONMENT_VARIABLE,
    ] {
        assert!(
            !default_names.contains(&flat),
            "{flat} was consolidated into a grouped tool but is still advertised in get_default_tools()"
        );
    }

    for grouped in [
        tn::EVENTS,
        tn::CHANGES,
        tn::THREAD_QUEUE,
        tn::MEMORY,
        tn::THREADS,
        tn::ENV_VARS,
        tn::MCP,
        tn::PLUGINS,
    ] {
        let n = grouped_names
            .iter()
            .filter(|g| g.as_str() == grouped)
            .count();
        assert_eq!(
            n, 1,
            "grouped tool {grouped} must be contributed exactly once, got {n}"
        );
    }

    for standalone in [
        tn::READ_FILE,
        tn::WRITE_FILE,
        tn::EDIT_FILE,
        tn::RUN_BASH,
        tn::RUN_PYTHON,
        tn::GREP_FILES,
        tn::RUN_THREAD,
        tn::RUN_CODING_AGENT,
        tn::FOLLOW_UP_CHILD_THREAD,
    ] {
        assert!(
            default_names.contains(&standalone),
            "hot single-purpose tool {standalone} must remain standalone in get_default_tools()"
        );
    }
}

#[test]
fn events_grouped_tool_exposes_every_action() {
    let tools = crate::capability_manifest::llm_tools();
    let tool = tools
        .iter()
        .find(|t| t.name == tn::EVENTS)
        .expect("grouped `events` tool must be contributed by the manifest");
    let action_names: Vec<&str> = tool
        .parameters
        .get("properties")
        .and_then(|p| p.get("action"))
        .and_then(|a| a.get("enum"))
        .and_then(|v| v.as_array())
        .expect("events tool must declare an action enum")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(action_names, vec!["emit", "query", "count", "event_types"]);
    for alias in [
        tn::EMIT_EVENT,
        tn::QUERY_EVENTS,
        tn::COUNT_EVENTS,
        tn::LIST_EVENT_TYPES,
    ] {
        let domain = crate::capability_manifest::domain_for_tool(alias)
            .unwrap_or_else(|| panic!("alias {alias} must resolve"));
        assert_eq!(domain.name, "events");
    }
}

#[test]
fn thread_queue_grouped_tool_exposes_list_and_update_policy() {
    let tools = crate::capability_manifest::llm_tools();
    let tool = tools
        .iter()
        .find(|t| t.name == tn::THREAD_QUEUE)
        .expect("grouped `thread_queue` tool must be contributed by the manifest");

    let props = tool
        .parameters
        .get("properties")
        .expect("thread_queue tool must declare properties");
    let action_names: Vec<&str> = props
        .get("action")
        .and_then(|a| a.get("enum"))
        .and_then(|v| v.as_array())
        .expect("thread_queue tool must declare an action enum")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(action_names, vec!["list", "update_policy"]);

    for field in [
        "max_concurrent_total",
        "max_concurrent_event_trigger",
        "max_concurrent_cron",
        "max_concurrent_sub_thread",
        "max_concurrent_coding_agent",
        "max_concurrent_per_trigger",
        "max_queued_per_trigger",
        "reserved_background",
        "max_event_trigger_depth",
        "max_concurrent_children_per_thread",
        "overflow",
    ] {
        assert!(
            props.get(field).is_some(),
            "thread_queue tool schema missing policy field `{field}`"
        );
    }

    for alias in [tn::LIST_THREAD_QUEUE, tn::UPDATE_THREAD_QUEUE_POLICY] {
        let domain = crate::capability_manifest::domain_for_tool(alias)
            .unwrap_or_else(|| panic!("alias {alias} must resolve"));
        assert_eq!(domain.name, "thread_queue");
    }
}

#[test]
fn env_vars_grouped_tool_exposes_list_set_delete() {
    let tools = crate::capability_manifest::llm_tools();
    let tool = tools
        .iter()
        .find(|t| t.name == tn::ENV_VARS)
        .expect("grouped `env_vars` tool must be contributed by the manifest");

    let props = tool
        .parameters
        .get("properties")
        .expect("env_vars tool must declare properties");
    let action_names: Vec<&str> = props
        .get("action")
        .and_then(|a| a.get("enum"))
        .and_then(|v| v.as_array())
        .expect("env_vars tool must declare an action enum")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(action_names, vec!["list", "set", "delete"]);

    for field in ["name", "value"] {
        assert!(
            props.get(field).is_some(),
            "env_vars tool schema missing property `{field}`"
        );
    }

    let domain = crate::capability_manifest::domain_for_tool(tn::SET_ENVIRONMENT_VARIABLE)
        .expect("set_environment_variable alias must resolve");
    assert_eq!(domain.name, "env_vars");
}

#[test]
fn send_notification_schema_exposes_optional_app_id() {
    let tool = get_notification_tool();
    let props = tool
        .parameters
        .get("properties")
        .expect("schema must have properties");
    let app_id = props
        .get("app_id")
        .expect("send_notification must expose app_id so the LLM can deep-link the push");
    assert_eq!(
        app_id.get("type").and_then(|v| v.as_str()),
        Some("string"),
        "app_id must be a string"
    );
    let required = tool
        .parameters
        .get("required")
        .and_then(|v| v.as_array())
        .expect("schema must have required array");
    let required_names: Vec<&str> = required.iter().filter_map(|v| v.as_str()).collect();
    assert!(
        !required_names.contains(&"app_id"),
        "app_id must be optional, got required: {:?}",
        required_names
    );
}

#[test]
fn await_event_description_says_a_delivery_spends_the_subscription() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let tool = tools
        .iter()
        .find(|t| t.name == tn::AWAIT_EVENT)
        .expect("await_event must be registered in get_default_tools()");
    let d = &tool.description;

    assert!(
        d.contains("THE SUBSCRIPTION IS SPENT once it delivers"),
        "a delivery consumes the wait, and that has to be stated:\n{d}"
    );
    assert!(
        d.contains("call this again before that turn ends"),
        "the re-subscribe has to name the call AND the deadline:\n{d}"
    );
    assert!(
        d.contains("Saying you will re-subscribe is not re-subscribing"),
        "prose in place of the call is the failure worth naming:\n{d}"
    );
    assert!(
        d.contains("survives it untouched, so do not register those again"),
        "the do-not-register clause must stay scoped to the user-message case, \
         or it reads as advice for the delivery case:\n{d}"
    );
}

#[test]
fn await_event_description_says_an_already_happened_match_is_reported_not_delivered() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let tool = tools
        .iter()
        .find(|t| t.name == tn::AWAIT_EVENT)
        .expect("await_event must be registered in get_default_tools()");
    let d = &tool.description;

    assert!(
        d.contains("still check state before subscribing"),
        "a forward-only watch cannot cover the past, so the check survives:\n{d}"
    );
    assert!(
        d.contains("race between that check and this call"),
        "the race is the only thing the lookback excuses:\n{d}"
    );
    assert!(
        !d.contains("do not have to check first"),
        "an unscoped 'no need to check' arms waits that can never fire:\n{d}"
    );
    assert!(
        d.contains("WATCHES FORWARD ONLY"),
        "why a reported match will never reach it:\n{d}"
    );
    assert!(
        d.contains("report, not a delivery"),
        "the model owes the report an action inside this turn:\n{d}"
    );
}

#[test]
fn await_event_description_names_the_real_subscription_cap() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let tool = tools
        .iter()
        .find(|t| t.name == tn::AWAIT_EVENT)
        .expect("await_event must be registered in get_default_tools()");
    let cap = crate::core::event_subscription::limits::MAX_RECENT_SUBSCRIPTIONS;
    let minutes = crate::core::event_subscription::limits::RECENT_SUBSCRIPTION_WINDOW_SECS / 60;

    assert!(
        tool.description
            .contains(&format!("After {cap} subscriptions in {minutes} minutes")),
        "the cap and its window must be interpolated from the constants, not \
         restated as a literal that drifts from the refusal the model actually \
         hits:\n{}",
        tool.description
    );
}

#[test]
fn await_event_description_carves_out_the_threads_own_child() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let tool = tools
        .iter()
        .find(|t| t.name == tn::AWAIT_EVENT)
        .expect("await_event must be registered in get_default_tools()");
    let d = &tool.description;

    assert!(
        d.contains("MATCHING IS WORKSPACE-WIDE"),
        "watching another thread is a supported use, and saying so is what stops \
         the exclusion below being read as 'a cross-thread wait might not \
         fire':\n{d}"
    );
    assert!(
        d.contains("NOT YOUR OWN CHILD'S"),
        "the redundant case has to be excluded by name, or the fan-in is \
         invisible to the model:\n{d}"
    );
    assert!(
        d.contains("so a wait duplicates it"),
        "the exclusion's reason must be redundancy, never impossibility:\n{d}"
    );
    assert!(
        d.contains("a thread you did not spawn finishing"),
        "the use-list must scope its thread case to a thread the caller did not \
         spawn, or it invites the very call the paragraph below forbids:\n{d}"
    );
    assert!(
        d.contains("child_thread_id"),
        "the legitimate case (a completion that is not your own child's) has to \
         name how to target it, or the exclusion reads as a blanket ban:\n{d}"
    );
}

#[test]
fn every_built_in_tool_name_is_wire_safe() {
    let offenders: Vec<String> = get_default_tools(&ToolCapabilities::all_open())
        .into_iter()
        .chain(crate::capability_manifest::llm_tools())
        .map(|t| t.name)
        .filter(|n| !crate::llm::validate::is_wire_safe_tool_name(n))
        .collect();
    assert!(
        offenders.is_empty(),
        "tool names must match ^[a-zA-Z0-9_-]{{1,128}}$, or the Anthropic API \
         rejects every request carrying them: {:?}",
        offenders
    );
}

fn offered_names(caps: &ToolCapabilities) -> Vec<String> {
    get_default_tools(caps)
        .into_iter()
        .chain(chat_tail_tools(caps))
        .map(|t| t.name)
        .collect()
}

const MAILBOX_TOOLS: [&str; 4] = [
    tn::SEND_EMAIL,
    tn::READ_EMAILS,
    tn::READ_EMAIL,
    tn::SAVE_EMAIL_ATTACHMENT,
];

#[test]
fn a_workspace_with_no_email_account_is_offered_no_mailbox_tool() {
    let names = offered_names(&ToolCapabilities::default());
    for tool in MAILBOX_TOOLS {
        assert!(
            !names.contains(&tool.to_string()),
            "{tool} needs an account to resolve, so a workspace with none must \
             not be offered it"
        );
    }
}

#[test]
fn configure_email_survives_the_gate_so_email_can_be_set_up_at_all() {
    let names = offered_names(&ToolCapabilities::default());
    assert!(
        names.contains(&tn::CONFIGURE_EMAIL.to_string()),
        "gating configure_email makes the first email account unreachable"
    );
}

#[test]
fn one_email_account_opens_the_whole_family() {
    let caps = ToolCapabilities {
        email_account: true,
        ..ToolCapabilities::default()
    };
    let names = offered_names(&caps);
    for tool in MAILBOX_TOOLS.into_iter().chain([tn::CONFIGURE_EMAIL]) {
        assert!(
            names.contains(&tool.to_string()),
            "{tool} must be offered once the workspace has an account"
        );
    }
}

#[test]
fn no_tool_array_offers_execute_intent() {
    for caps in [ToolCapabilities::default(), ToolCapabilities::all_open()] {
        assert!(
            !chat_wire_order(&caps).contains(&tn::EXECUTE_INTENT.to_string()),
            "execute_intent is retired, yet {caps:?} offers it"
        );
    }
}

#[test]
fn generate_image_is_offered_exactly_when_a_provider_is_configured() {
    assert!(
        !offered_names(&ToolCapabilities::default()).contains(&tn::GENERATE_IMAGE.to_string()),
        "no provider can synthesize an image, so nothing may offer to"
    );

    let caps = ToolCapabilities {
        image_provider: true,
        ..ToolCapabilities::default()
    };
    let names = offered_names(&caps);
    assert!(names.contains(&tn::GENERATE_IMAGE.to_string()));
    for always in [tn::VIEW_IMAGE, tn::SAVE_THREAD_IMAGE] {
        assert!(
            offered_names(&ToolCapabilities::default()).contains(&always.to_string()),
            "{always} reads an existing image and needs no provider"
        );
    }
}

#[test]
fn judge_is_offered_exactly_when_a_judgment_provider_is_configured() {
    assert!(
        !offered_names(&ToolCapabilities::default()).contains(&tn::JUDGE.to_string()),
        "no provider can answer a typed question, so nothing may offer to"
    );

    let caps = ToolCapabilities {
        judgment_provider: true,
        ..ToolCapabilities::default()
    };
    assert!(offered_names(&caps).contains(&tn::JUDGE.to_string()));
}

#[test]
fn the_judge_schema_tells_the_agent_to_batch() {
    let caps = ToolCapabilities {
        judgment_provider: true,
        ..ToolCapabilities::default()
    };
    let judge = get_default_tools(&caps)
        .into_iter()
        .find(|t| t.name == tn::JUDGE)
        .expect("the judge schema is offered");
    assert!(
        judge.description.contains("ONE CALL"),
        "the batching rule must survive an edit to this description: {}",
        judge.description
    );
    assert!(
        judge.description.contains("TypeSafe"),
        "the agent composes the state, so it has to be told where it goes"
    );
}

#[test]
fn the_mode_on_array_is_a_strict_subset_of_the_mode_off_one() {
    let control = ToolCapabilities::all_open();
    let lean = ToolCapabilities {
        context_mode: true,
        ..ToolCapabilities::all_open()
    };

    let lean_names = offered_names(&lean);
    let control_names = offered_names(&control);
    for name in &lean_names {
        assert!(
            control_names.contains(name),
            "{name} is offered under the mode and nowhere else, so the mode adds a tool"
        );
    }
    assert!(!lean_names.contains(&tn::TODO_WRITE.to_string()));
    assert!(control_names.contains(&tn::TODO_WRITE.to_string()));
    for retired in ["keep_in_context", "scratchpad", "dismiss_from_context"] {
        assert!(
            !control_names.contains(&retired.to_string())
                && !lean_names.contains(&retired.to_string()),
            "{retired} is retired, in both arms"
        );
    }

    let others = |caps: &ToolCapabilities| {
        serde_json::to_string(
            &get_default_tools(caps)
                .into_iter()
                .chain(chat_tail_tools(caps))
                .filter(|t| t.name != tn::TODO_WRITE)
                .collect::<Vec<_>>(),
        )
        .expect("the tools array serializes")
    };
    assert_eq!(others(&control), others(&lean));
}

#[test]
fn two_callers_in_one_workspace_get_a_byte_identical_array() {
    let wire = |caps: &ToolCapabilities| {
        serde_json::to_string(
            &get_default_tools(caps)
                .into_iter()
                .chain(chat_tail_tools(caps))
                .collect::<Vec<_>>(),
        )
        .expect("the tools array serializes")
    };

    for caps in [
        ToolCapabilities::default(),
        ToolCapabilities::all_open(),
        ToolCapabilities {
            email_account: true,
            image_provider: true,
            judgment_provider: false,
            context_mode: false,
            memory_tree: false,
            reactions: false,
            coding_agents: Vec::new(),
        },
    ] {
        assert_eq!(
            wire(&caps),
            wire(&caps),
            "one workspace's array must be byte-identical for every caller"
        );
    }
}

#[test]
fn a_closed_gate_removes_schemas_without_reordering_the_survivors() {
    let all = offered_names(&ToolCapabilities::all_open());
    let none = offered_names(&ToolCapabilities::default());

    assert!(none.len() < all.len(), "the gates must remove something");
    let surviving: Vec<&String> = all.iter().filter(|n| none.contains(n)).collect();
    let actual: Vec<&String> = none.iter().collect();
    assert_eq!(
        surviving, actual,
        "a gated array must be the ungated one with rows deleted, in order"
    );
}

#[test]
fn every_offered_schema_comes_from_a_gated_registry_row() {
    let from_rows: Vec<String> = FAMILIES
        .iter()
        .chain(CHAT_TAIL)
        .flat_map(|(_, build)| build.render(&ToolCapabilities::all_open()))
        .map(|t| t.name)
        .collect();

    assert_eq!(
        from_rows,
        offered_names(&ToolCapabilities::all_open()),
        "a schema reached the array from somewhere other than a registry row"
    );
}

const FROZEN_WIRE_ORDER: &[&str] = &[
    "read_file",
    "write_file",
    "edit_file",
    "run_python",
    "run_python_background",
    "run_bash",
    "run_bash_background",
    "bash_output",
    "bash_kill",
    "list_files",
    "glob_files",
    "grep_files",
    "copy_file",
    "delete_file",
    "reload_proxy_modules",
    "proxy_request",
    "http_request",
    "import_file",
    "git_clone",
    "get_backup_status",
    "fetch_news",
    "browser_open",
    "browser_extract",
    "browser_click",
    "browser_type",
    "browser_eval",
    "browser_screenshot",
    "browser_close",
    "browser_forget_login",
    "browser_clear_data",
    "web_search",
    "request_credential",
    "configure_email",
    "send_email",
    "read_emails",
    "read_email",
    "save_email_attachment",
    "create_app",
    "list_apps",
    "load_knowhow",
    "unload_knowhow",
    "refresh_app",
    "capture_app",
    "connect_oauth_account",
    "run_thread",
    "run_coding_agent",
    "follow_up_child_thread",
    "ask_user_question",
    "await_event",
    "list_event_waits",
    "cancel_event_wait",
    "todo_write",
    "judge",
    "send_notification",
    "notifications",
    "preferences",
    "triggers",
    "trigger_groups",
    "events",
    "changes",
    "threads",
    "memory",
    "thread_queue",
    "env_vars",
    "manage_models",
    "manage_repositories",
    "mcp",
    "plugins",
    "widgets",
    "terminal_suggestions",
    "navigate_ui",
    "save_thread_image",
    "view_image",
    "generate_image",
    "request_read",
    "expect_wake",
    "react",
];

fn chat_wire_order(caps: &ToolCapabilities) -> Vec<String> {
    get_default_tools(caps)
        .into_iter()
        .chain([get_notification_tool()])
        .chain(crate::capability_manifest::llm_tools())
        .chain(chat_tail_tools(caps))
        .map(|t| t.name)
        .collect()
}

#[test]
fn the_memory_module_swaps_memory_for_recall_in_one_slot() {
    let names = |caps: &ToolCapabilities| -> Vec<String> {
        crate::capability_manifest::llm_tools_for(caps)
            .into_iter()
            .map(|t| t.name)
            .collect()
    };
    let classic = names(&ToolCapabilities {
        memory_tree: false,
        ..ToolCapabilities::all_open()
    });
    let tree = names(&ToolCapabilities::all_open());

    assert!(classic.iter().any(|n| n == tn::MEMORY));
    assert!(!classic.iter().any(|n| n == tn::RECALL));
    let swapped: Vec<String> = classic
        .iter()
        .map(|n| {
            if n == tn::MEMORY {
                tn::RECALL.to_string()
            } else {
                n.clone()
            }
        })
        .collect();
    assert_eq!(swapped, tree);
}

#[test]
fn the_wire_order_is_frozen() {
    assert_eq!(
        chat_wire_order(&ToolCapabilities::all_open()),
        FROZEN_WIRE_ORDER,
        "the tools array reordered. That rewrites the first cache segment for \
         every workspace on this build, so it is only ever deliberate: update \
         FROZEN_WIRE_ORDER in the same change, and say why the order moved."
    );
}

#[test]
fn only_the_reads_and_edit_file_accept_a_repo_argument() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let takes_repo = |name: &str| {
        tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} must be registered"))
            .parameters
            .get("properties")
            .and_then(|p| p.get("repo"))
            .is_some()
    };

    for name in [tn::READ_FILE, tn::GLOB_FILES, tn::GREP_FILES, tn::EDIT_FILE] {
        assert!(takes_repo(name), "{name} must accept `repo`");
    }
    for name in [tn::WRITE_FILE, tn::DELETE_FILE, tn::COPY_FILE] {
        assert!(
            !takes_repo(name),
            "{name} must NOT accept `repo`: a repo write goes through run_coding_agent"
        );
    }
}

#[test]
fn edit_file_commit_flag_states_that_nothing_is_committed() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let edit = tools.iter().find(|t| t.name == tn::EDIT_FILE).unwrap();
    let commit = edit
        .parameters
        .get("properties")
        .and_then(|p| p.get("commit"))
        .expect("edit_file must expose `commit`");
    let desc = commit
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or_default();

    assert_eq!(commit.get("type").and_then(|v| v.as_str()), Some("boolean"));
    assert!(desc.contains("false"), "got: {desc:?}");
    assert!(desc.contains("commits nothing"), "got: {desc:?}");
    assert!(desc.contains("git diff"), "got: {desc:?}");

    for name in [tn::WRITE_FILE, tn::COPY_FILE, tn::DELETE_FILE] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        assert!(
            tool.parameters
                .get("properties")
                .and_then(|p| p.get("commit"))
                .is_none(),
            "{name} must not offer `commit`: everything it writes is committed"
        );
    }
}

#[test]
fn every_repo_argument_is_the_same_schema() {
    let tools = get_default_tools(&ToolCapabilities::all_open());
    let schema_for = |name: &str| {
        tools
            .iter()
            .find(|t| t.name == name)
            .unwrap()
            .parameters
            .get("properties")
            .and_then(|p| p.get("repo"))
            .cloned()
            .unwrap_or_else(|| panic!("{name} must accept `repo`"))
    };

    let baseline = schema_for(tn::READ_FILE);
    for name in [tn::GLOB_FILES, tn::GREP_FILES, tn::EDIT_FILE] {
        assert_eq!(schema_for(name), baseline, "{name} drifted from read_file");
    }
    let desc = baseline
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    assert!(
        desc.contains("manage_repositories"),
        "the arg must name how to discover a repo: {desc:?}"
    );
}

mod guard_tests {
    use super::*;

    #[test]
    fn load_knowhow_schema_example_resolves_to_shipped_knowhow() {
        let tools = get_default_tools(&ToolCapabilities::all_open());
        let tool = tools
            .iter()
            .find(|t| t.name == tn::LOAD_KNOWHOW)
            .expect("load_knowhow must be in the default chat tool set");
        let id_description = tool
            .parameters
            .get("properties")
            .and_then(|v| v.get("id"))
            .and_then(|v| v.get("description"))
            .and_then(|v| v.as_str())
            .expect("load_knowhow.id must have a description");

        let removed_workspace_specific_example = ["lucidos", "cross-workspace"].join("/");
        assert!(
            !id_description.contains(&removed_workspace_specific_example),
            "schema must not point at the removed workspace-specific example: {id_description:?}"
        );

        let example = "system-knowhow/best-practices";
        assert!(
            id_description.contains(example),
            "schema should advertise a shipped knowhow example, got: {id_description:?}"
        );

        let system_id = example
            .strip_prefix(lucidos_events::core::data_prefixes::SYSTEM_KNOWHOW_PREFIX)
            .expect("example must use the system knowhow prefix");
        let repo = crate::paths::repo_root().expect("repo root resolves under cargo test");
        let system_dir = repo.join("system-knowhow");
        let exists = system_dir.join(format!("{system_id}.md")).is_file()
            || system_dir.join(system_id).is_dir();
        assert!(
            exists,
            "load_knowhow schema example must resolve to a shipped system knowhow doc"
        );
    }

    #[test]
    fn react_tool_is_gated_on_reactions_capability() {
        let closed = chat_tail_tools(&ToolCapabilities::default());
        assert!(!closed.iter().any(|t| t.name == "react"));
        let open = chat_tail_tools(&ToolCapabilities {
            reactions: true,
            ..ToolCapabilities::default()
        });
        assert!(open.iter().any(|t| t.name == "react"));
    }

    #[test]
    fn every_default_tool_has_a_step_label() {
        let args = serde_json::json!({});
        let unlabelled: Vec<String> = get_default_tools(&ToolCapabilities::all_open())
            .into_iter()
            .map(|t| t.name)
            .filter(|name| crate::core::tool_label(name, &args).is_none())
            .collect();
        assert!(
            unlabelled.is_empty(),
            "default tools missing a step label: {unlabelled:?}"
        );
    }
}
