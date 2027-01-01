use super::*;
use crate::engine::thread_events::ProviderError;
use crate::runtime::agent_runtime::ToolCallStatus;

fn parse_one_line(line: &str) -> Vec<AgentEvent> {
    parse_line(&mut CcStreamState::default(), line)
}

fn assistant_usage_frame(message_id: Option<&str>, input: u64, output: u64) -> String {
    let id_field = match message_id {
        Some(id) => format!(r#""id":"{}","#, id),
        None => String::new(),
    };
    format!(
        r#"{{"type":"assistant","message":{{{}"role":"assistant","model":"claude-opus-4-7","content":[{{"type":"text","text":"hi"}}],"usage":{{"input_tokens":{},"output_tokens":{},"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}}}}"#,
        id_field, input, output
    )
}

fn usage_count(events: &[AgentEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, AgentEvent::Usage { .. }))
        .count()
}

#[test]
fn parse_system_init_mcp_server_statuses() {
    let events = parse_one_line(
        r#"{
        "type":"system","subtype":"init","session_id":"abc",
        "mcp_servers":[{"name":"calendar","status":"needs-auth","source":"user"},
                       {"name":"search","status":"connected"}]
    }"#,
    );
    let [AgentEvent::Init { mcp_servers, .. }] = events.as_slice() else {
        panic!("expected init");
    };
    let mcp_servers = mcp_servers.as_ref().unwrap();
    assert_eq!(mcp_servers.len(), 2);
    assert_eq!(mcp_servers[0].name, "calendar");
    assert!(mcp_servers[0].needs_sign_in);
    assert_eq!(mcp_servers[1].status, "connected");
    assert!(!mcp_servers[1].needs_sign_in);
}

#[test]
fn parse_system_init() {
    let line = r#"{"type":"system","subtype":"init","session_id":"abc-123","tools":[]}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::Init {
            session_id,
            model,
            slash_commands,
            ..
        } => {
            assert_eq!(session_id, "abc-123");
            assert!(model.is_none());
            assert!(slash_commands.is_empty());
        }
        other => panic!("Expected Init, got {:?}", other),
    }
}

#[test]
fn parse_system_init_carries_the_claude_code_version() {
    let line =
        r#"{"type":"system","subtype":"init","session_id":"s-1","claude_code_version":"2.1.281"}"#;
    match &parse_one_line(line)[0] {
        AgentEvent::Init { agent_version, .. } => {
            assert_eq!(agent_version.as_deref(), Some("2.1.281"));
        }
        other => panic!("Expected Init, got {:?}", other),
    }
    match &parse_one_line(r#"{"type":"system","subtype":"init","session_id":"s-1"}"#)[0] {
        AgentEvent::Init { agent_version, .. } => assert_eq!(agent_version, &None),
        other => panic!("Expected Init, got {:?}", other),
    }
}

#[test]
fn parse_compact_boundary_records_the_compaction() {
    let line = r#"{"type":"system","subtype":"compact_boundary","session_id":"s-1","uuid":"0b1c2d3e-4f50-4617-8293-a4b5c6d7e8f9","compact_metadata":{"trigger":"auto","pre_tokens":384213,"post_tokens":58702}}"#;
    match &parse_one_line(line)[..] {
        [AgentEvent::Compacted {
            trigger,
            pre_tokens,
            post_tokens,
        }] => {
            assert_eq!(trigger, "auto");
            assert_eq!(*pre_tokens, Some(384_213));
            assert_eq!(*post_tokens, Some(58_702));
        }
        other => panic!("Expected Compacted, got {other:?}"),
    }
    let without_after = r#"{"type":"system","subtype":"compact_boundary","session_id":"s-1","compact_metadata":{"trigger":"manual","pre_tokens":120000}}"#;
    match &parse_one_line(without_after)[..] {
        [AgentEvent::Compacted {
            trigger,
            post_tokens,
            ..
        }] => {
            assert_eq!(trigger, "manual");
            assert_eq!(*post_tokens, None);
        }
        other => panic!("Expected Compacted, got {other:?}"),
    }
}

#[test]
fn parse_system_init_with_model() {
    let line = r#"{"type":"system","subtype":"init","session_id":"s-1","model":"claude-opus-4-6","tools":[]}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::Init {
            session_id, model, ..
        } => {
            assert_eq!(session_id, "s-1");
            assert_eq!(model.as_deref(), Some("claude-opus-4-6"));
        }
        other => panic!("Expected Init, got {:?}", other),
    }
}

#[test]
fn parse_system_init_with_slash_commands() {
    let line = r#"{"type":"system","subtype":"init","session_id":"s-1","slash_commands":["compact","clear","help","my-skill"]}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::Init {
            session_id,
            slash_commands,
            ..
        } => {
            assert_eq!(session_id, "s-1");
            assert_eq!(slash_commands, &["compact", "clear", "help", "my-skill"]);
        }
        other => panic!("Expected Init, got {:?}", other),
    }
}

#[test]
fn parse_system_init_with_skills() {
    let line = r#"{"type":"system","subtype":"init","session_id":"s-1","slash_commands":["compact","clear","bugfix","superpowers:brainstorming"],"skills":["bugfix","superpowers:brainstorming"]}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::Init {
            session_id,
            slash_commands,
            skills,
            ..
        } => {
            assert_eq!(session_id, "s-1");
            assert_eq!(
                slash_commands,
                &["compact", "clear", "bugfix", "superpowers:brainstorming"]
            );
            assert_eq!(skills, &["bugfix", "superpowers:brainstorming"]);
        }
        other => panic!("Expected Init, got {:?}", other),
    }
}

#[test]
fn parse_assistant_text() {
    let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Hello world"}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::Message {
            role,
            text,
            opens_block,
        } => {
            assert_eq!(role, "assistant");
            assert_eq!(text, "Hello world");
            assert!(opens_block, "a Claude Code text block is always whole");
        }
        other => panic!("Expected Message, got {:?}", other),
    }
}

#[test]
fn parse_assistant_tool_use() {
    let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu_1","name":"Read","input":{"file_path":"/tmp/test.rs"}}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::ToolUse {
            name, input, id, ..
        } => {
            assert_eq!(name, "Read");
            assert_eq!(input["file_path"], "/tmp/test.rs");
            assert_eq!(id, "tu_1", "tool_use_id must be extracted so the QuestionCard can match answers to the originating question");
        }
        other => panic!("Expected ToolUse, got {:?}", other),
    }
}

#[test]
fn parse_assistant_tool_use_missing_id() {
    let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Read","input":{}}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::ToolUse { id, .. } => {
            assert!(id.is_empty(), "missing id should default to empty string");
        }
        other => panic!("Expected ToolUse, got {:?}", other),
    }
}

#[test]
fn parse_assistant_mixed_content() {
    let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Let me read that."},{"type":"tool_use","id":"tu_1","name":"Read","input":{"file_path":"/tmp/x"}}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 2);
    assert!(matches!(&events[0], AgentEvent::Message { .. }));
    assert!(matches!(&events[1], AgentEvent::ToolUse { .. }));
}

#[test]
fn parse_assistant_extracts_usage() {
    let line = r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-4-7","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":1234,"output_tokens":56,"cache_read_input_tokens":900,"cache_creation_input_tokens":100}}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 2, "expected one Message and one Usage");
    assert!(matches!(&events[0], AgentEvent::Message { .. }));
    match &events[1] {
        AgentEvent::Usage {
            model,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            ..
        } => {
            assert_eq!(model.as_deref(), Some("claude-opus-4-7"));
            assert_eq!(*input_tokens, 1234);
            assert_eq!(*output_tokens, 56);
            assert_eq!(*cache_read_tokens, 900);
            assert_eq!(*cache_creation_tokens, 100);
        }
        other => panic!("Expected Usage, got {:?}", other),
    }
}

fn cache_creation_1h(events: &[AgentEvent]) -> Vec<Option<u32>> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Usage {
                cache_creation_1h_tokens,
                ..
            } => Some(*cache_creation_1h_tokens),
            _ => None,
        })
        .collect()
}

#[test]
fn an_assistant_frame_reports_the_1_hour_part_of_its_cache_write() {
    let split = r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-4-7","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":54002,"cache_read_input_tokens":0,"output_tokens":354,"service_tier":"standard","cache_creation":{"ephemeral_1h_input_tokens":54002,"ephemeral_5m_input_tokens":0}}}}"#;
    assert_eq!(
        cache_creation_1h(&parse_one_line(split)),
        vec![Some(54_002)]
    );

    let unsplit = assistant_usage_frame(None, 1_234, 56);
    assert_eq!(
        cache_creation_1h(&parse_one_line(&unsplit)),
        vec![None],
        "a block with no split reports none, not a zero"
    );
}

#[test]
fn a_streamed_call_keeps_the_split_its_message_start_reported() {
    let mut state = CcStreamState::default();
    let start = stream_event(
        r#"{"type":"message_start","message":{"id":"msg_ttl","model":"claude-sonnet-5","usage":{"input_tokens":2,"cache_read_input_tokens":0,"cache_creation_input_tokens":900,"output_tokens":4,"cache_creation":{"ephemeral_1h_input_tokens":900,"ephemeral_5m_input_tokens":0}}}}"#,
        None,
    );
    parse_line(&mut state, &start);
    let events = parse_line(&mut state, &message_delta(2, 0, 900, 40));
    assert_eq!(cache_creation_1h(&events), vec![Some(900)]);
}

#[test]
fn parse_assistant_usage_skipped_when_all_zero() {
    let line = r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-4-7","content":[{"type":"text","text":"continuing"}],"usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#;
    let events = parse_one_line(line);
    assert_eq!(
        events.len(),
        1,
        "all-zero usage frames must produce only the Message"
    );
    assert!(matches!(&events[0], AgentEvent::Message { .. }));
}

#[test]
fn parse_assistant_usage_reported_once_per_message_id() {
    let mut state = CcStreamState::default();
    let frame = assistant_usage_frame(Some("msg_repeat"), 208_908, 2);

    let all: Vec<AgentEvent> = (0..3)
        .flat_map(|_| parse_line(&mut state, &frame))
        .collect();

    assert_eq!(
        usage_count(&all),
        1,
        "three frames of one assistant message are one API call, got {:?}",
        all
    );
    assert_eq!(
        all.iter()
            .filter(|e| matches!(e, AgentEvent::Message { .. }))
            .count(),
        3,
        "only the Usage is deduped: each frame's own content block still emits"
    );
}

#[test]
fn parse_assistant_usage_distinct_message_ids_both_report() {
    let mut state = CcStreamState::default();
    let first = parse_line(&mut state, &assistant_usage_frame(Some("msg_a"), 1000, 7));
    let second = parse_line(&mut state, &assistant_usage_frame(Some("msg_b"), 1000, 7));

    assert_eq!(usage_count(&first), 1);
    assert_eq!(
        usage_count(&second),
        1,
        "a different message id is a different API call however identical its usage"
    );
}

#[test]
fn parse_assistant_usage_dedupes_across_interleaved_messages() {
    let mut state = CcStreamState::default();
    let a = assistant_usage_frame(Some("msg_parent"), 5000, 11);
    let b = assistant_usage_frame(Some("msg_subagent"), 900, 4);

    let all: Vec<AgentEvent> = [&a, &b, &a, &b]
        .iter()
        .flat_map(|f| parse_line(&mut state, f))
        .collect();

    assert_eq!(
        usage_count(&all),
        2,
        "two interleaved messages are two API calls, got {:?}",
        all
    );
}

#[test]
fn parse_assistant_usage_dedup_survives_wide_interleaving() {
    let mut state = CcStreamState::default();
    let frames: Vec<String> = (0..40)
        .map(|i| assistant_usage_frame(Some(&format!("msg_{}", i)), 1000 + i, 5))
        .collect();

    let first_pass: Vec<AgentEvent> = frames
        .iter()
        .flat_map(|f| parse_line(&mut state, f))
        .collect();
    let second_pass: Vec<AgentEvent> = frames
        .iter()
        .flat_map(|f| parse_line(&mut state, f))
        .collect();

    assert_eq!(
        usage_count(&first_pass),
        40,
        "40 distinct calls, 40 reports"
    );
    assert_eq!(
        usage_count(&second_pass),
        0,
        "a second frame of each of those 40 messages is no new call at all"
    );
}

#[test]
fn parse_assistant_usage_claims_are_released_at_the_turn_terminal() {
    let mut state = CcStreamState::default();
    let frame = assistant_usage_frame(Some("msg_turn_1"), 7000, 21);

    let before = parse_line(&mut state, &frame);
    let repeat_within_turn = parse_line(&mut state, &frame);
    parse_line(
        &mut state,
        r#"{"type":"result","result":"Done.","duration_ms":10}"#,
    );
    let after_terminal = parse_line(&mut state, &frame);

    assert_eq!(usage_count(&before), 1);
    assert_eq!(usage_count(&repeat_within_turn), 0);
    assert_eq!(
        usage_count(&after_terminal),
        1,
        "past the terminal the id is forgotten, and re-reporting a straggler is \
         the safe direction"
    );
}

#[test]
fn parse_assistant_usage_without_message_id_always_reports() {
    let mut state = CcStreamState::default();
    let frame = assistant_usage_frame(None, 1234, 56);

    let all: Vec<AgentEvent> = (0..2)
        .flat_map(|_| parse_line(&mut state, &frame))
        .collect();

    assert_eq!(
        usage_count(&all),
        2,
        "an id-less frame must never be suppressed, got {:?}",
        all
    );
}

#[test]
fn parse_assistant_all_zero_usage_does_not_consume_its_message_id() {
    let mut state = CcStreamState::default();
    let zeroed = parse_line(&mut state, &assistant_usage_frame(Some("msg_z"), 0, 0));
    let real = parse_line(&mut state, &assistant_usage_frame(Some("msg_z"), 4321, 9));

    assert_eq!(
        usage_count(&zeroed),
        0,
        "the all-zero skip still holds, got {:?}",
        zeroed
    );
    assert_eq!(
        usage_count(&real),
        1,
        "a real call must report even when a zeroed frame claimed its id first"
    );
}

fn stream_event(event: &str, parent_tool_use_id: Option<&str>) -> String {
    let parent = parent_tool_use_id.map_or("null".to_string(), |p| format!(r#""{p}""#));
    format!(r#"{{"type":"stream_event","event":{event},"parent_tool_use_id":{parent}}}"#)
}

fn message_start(message_id: &str, input: u64, cache_read: u64, cache_creation: u64) -> String {
    stream_event(
        &format!(
            r#"{{"type":"message_start","message":{{"id":"{message_id}","model":"claude-sonnet-5","usage":{{"input_tokens":{input},"cache_read_input_tokens":{cache_read},"cache_creation_input_tokens":{cache_creation},"output_tokens":4}}}}}}"#
        ),
        None,
    )
}

fn message_delta(input: u64, cache_read: u64, cache_creation: u64, output: u64) -> String {
    stream_event(
        &format!(
            r#"{{"type":"message_delta","delta":{{"stop_reason":"tool_use"}},"usage":{{"input_tokens":{input},"cache_read_input_tokens":{cache_read},"cache_creation_input_tokens":{cache_creation},"output_tokens":{output}}}}}"#
        ),
        None,
    )
}

fn streamed_frame(message_id: &str, block: &str, parent_tool_use_id: Option<&str>) -> String {
    let parent = parent_tool_use_id.map_or("null".to_string(), |p| format!(r#""{p}""#));
    format!(
        r#"{{"type":"assistant","parent_tool_use_id":{parent},"message":{{"id":"{message_id}","role":"assistant","model":"claude-sonnet-5","content":[{block}],"usage":{{"input_tokens":2,"cache_read_input_tokens":0,"cache_creation_input_tokens":26845,"output_tokens":4}}}}}}"#
    )
}

const TEXT_BLOCK: &str = r#"{"type":"text","text":"hi"}"#;
const TOOL_BLOCK: &str = r#"{"type":"tool_use","id":"toolu_1","name":"Bash","input":{}}"#;

fn usages(events: &[AgentEvent]) -> Vec<(u32, u32, u32, u32)> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                ..
            } => Some((
                *input_tokens,
                *cache_read_tokens,
                *cache_creation_tokens,
                *output_tokens,
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn a_streamed_call_reports_the_final_output_count_from_its_message_delta() {
    let mut state = CcStreamState::default();
    let lines = [
        message_start("msg_a", 2, 0, 26_845),
        streamed_frame("msg_a", TEXT_BLOCK, None),
        streamed_frame("msg_a", TOOL_BLOCK, None),
        message_delta(2, 0, 26_845, 121),
    ];
    let per_line: Vec<Vec<AgentEvent>> = lines.iter().map(|l| parse_line(&mut state, l)).collect();

    assert!(
        per_line[..3].iter().all(|events| usage_count(events) == 0),
        "no frame reports the call before its final count is known, got {per_line:?}"
    );
    assert_eq!(usages(&per_line[3]), vec![(2, 0, 26_845, 121)]);
    let model = per_line[3].iter().find_map(|e| match e {
        AgentEvent::Usage { model, .. } => model.clone(),
        _ => None,
    });
    assert_eq!(model.as_deref(), Some("claude-sonnet-5"));
}

#[test]
fn a_streamed_parent_call_reports_how_long_it_streamed() {
    let mut state = CcStreamState::default();
    parse_line(&mut state, &message_start("msg_d", 2, 0, 10));
    std::thread::sleep(std::time::Duration::from_millis(20));
    let events = parse_line(&mut state, &message_delta(2, 0, 10, 5));
    let duration = events.iter().find_map(|e| match e {
        AgentEvent::Usage { duration_ms, .. } => Some(*duration_ms),
        _ => None,
    });
    assert!(
        matches!(duration, Some(Some(ms)) if ms >= 20),
        "the call streamed for at least 20 ms, got {duration:?}"
    );

    parse_line(
        &mut state,
        &streamed_frame("msg_s", TEXT_BLOCK, Some("toolu_agent")),
    );
    let sub = parse_line(&mut state, &task_notification("toolu_agent", None));
    let sub_duration = sub.iter().find_map(|e| match e {
        AgentEvent::Usage { duration_ms, .. } => Some(*duration_ms),
        _ => None,
    });
    assert_eq!(
        sub_duration,
        Some(None),
        "a sub-agent call has no stream to time"
    );
}

#[test]
fn a_call_cut_off_before_its_message_delta_reports_at_the_turn_terminal() {
    let mut state = CcStreamState::default();
    parse_line(&mut state, &message_start("msg_cut", 2, 50_000, 300));
    parse_line(&mut state, &streamed_frame("msg_cut", TEXT_BLOCK, None));
    let terminal = parse_line(
        &mut state,
        r#"{"type":"result","is_error":true,"subtype":"error_during_execution","duration_ms":10}"#,
    );

    assert_eq!(usages(&terminal), vec![(2, 50_000, 300, 4)]);
    assert!(
        matches!(terminal.last(), Some(AgentEvent::Result { .. })),
        "the usage lands before the Result, got {terminal:?}"
    );
}

#[test]
fn a_call_without_a_message_delta_reports_when_the_next_one_starts() {
    let mut state = CcStreamState::default();
    parse_line(&mut state, &message_start("msg_1", 2, 1_000, 10));
    let second_start = parse_line(&mut state, &message_start("msg_2", 2, 1_010, 20));
    let second_end = parse_line(&mut state, &message_delta(2, 1_010, 20, 33));

    assert_eq!(usages(&second_start), vec![(2, 1_000, 10, 4)]);
    assert_eq!(usages(&second_end), vec![(2, 1_010, 20, 33)]);
}

#[test]
fn a_sub_agent_frame_still_reports_while_a_parent_message_is_open() {
    let mut state = CcStreamState::default();
    parse_line(&mut state, &message_start("msg_parent", 2, 0, 7_096));
    parse_line(
        &mut state,
        &streamed_frame("msg_sub", TOOL_BLOCK, Some("toolu_parent")),
    );
    let sub = parse_line(&mut state, &task_notification("toolu_parent", None));
    let parent_end = parse_line(&mut state, &message_delta(2, 0, 7_096, 168));

    assert_eq!(usages(&sub), vec![(2, 0, 26_845, 4)]);
    assert_eq!(usages(&parent_end), vec![(2, 0, 7_096, 168)]);
}

fn usage_models(events: &[AgentEvent]) -> Vec<Option<&str>> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Usage { model, .. } => Some(model.as_deref()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_sub_agent_usage_names_its_own_model_not_the_parents() {
    let mut state = CcStreamState::default();
    parse_line(&mut state, &message_start("msg_parent", 2, 0, 7_096));
    parse_line(
        &mut state,
        &streamed_frame("msg_sub", TOOL_BLOCK, Some("toolu_parent"))
            .replace("claude-sonnet-5", "claude-haiku-4-5-20251001"),
    );
    let sub = parse_line(&mut state, &task_notification("toolu_parent", None));
    let parent_end = parse_line(&mut state, &message_delta(2, 0, 7_096, 168));

    assert_eq!(usage_models(&sub), vec![Some("claude-haiku-4-5-20251001")]);
    assert_eq!(usage_models(&parent_end), vec![Some("claude-sonnet-5")]);
}

fn parents(events: &[AgentEvent]) -> Vec<Option<&str>> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolUse {
                parent_tool_use_id, ..
            }
            | AgentEvent::ToolResult {
                parent_tool_use_id, ..
            }
            | AgentEvent::Usage {
                parent_tool_use_id, ..
            } => Some(parent_tool_use_id.as_deref()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_sub_agent_call_and_its_usage_name_the_spawning_agent_call() {
    let mut state = CcStreamState::default();
    let mut sub = parse_line(
        &mut state,
        &streamed_frame("msg_sub", TOOL_BLOCK, Some("toolu_agent")),
    );
    sub.extend(parse_line(
        &mut state,
        &task_notification("toolu_agent", None),
    ));

    assert_eq!(
        parents(&sub),
        vec![Some("toolu_agent"), Some("toolu_agent")]
    );
}

fn api_call_ids(events: &[AgentEvent]) -> Vec<Option<&str>> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolUse { api_call_id, .. } | AgentEvent::Usage { api_call_id, .. } => {
                Some(api_call_id.as_deref())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_sub_agent_batch_and_its_usage_share_one_api_call_id() {
    let mut state = CcStreamState::default();
    let mut events = parse_line(
        &mut state,
        &streamed_frame("msg_sub", TOOL_BLOCK, Some("toolu_agent")),
    );
    events.extend(parse_line(
        &mut state,
        &streamed_frame("msg_sub", TOOL_BLOCK, Some("toolu_agent")),
    ));
    events.extend(parse_line(
        &mut state,
        &task_notification("toolu_agent", None),
    ));

    assert_eq!(kinds(&events), vec!["tool_use", "tool_use", "usage"]);
    assert_eq!(api_call_ids(&events), vec![Some("msg_sub"); 3]);
}

#[test]
fn the_sessions_batch_and_its_usage_share_one_api_call_id() {
    let mut state = CcStreamState::default();
    parse_line(&mut state, &message_start("msg_own", 2, 0, 7_096));
    let mut events = parse_line(&mut state, &streamed_frame("msg_own", TOOL_BLOCK, None));
    events.extend(parse_line(
        &mut state,
        &streamed_frame("msg_own", TOOL_BLOCK, None),
    ));
    events.extend(parse_line(&mut state, &message_delta(2, 0, 7_096, 168)));

    let calls_and_usage: Vec<_> = kinds(&events)
        .into_iter()
        .filter(|k| *k != "other")
        .collect();
    assert_eq!(calls_and_usage, vec!["tool_use", "tool_use", "usage"]);
    assert_eq!(api_call_ids(&events), vec![Some("msg_own"); 3]);
}

#[test]
fn the_parents_own_call_and_usage_carry_no_parent() {
    let mut state = CcStreamState::default();
    let own = parse_line(&mut state, &streamed_frame("msg_own", TOOL_BLOCK, None));

    assert_eq!(parents(&own), vec![None, None]);
}

#[test]
fn a_sub_agent_tool_result_names_the_spawning_agent_call() {
    let line = r#"{"type":"user","parent_tool_use_id":"toolu_agent","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}]}}"#;

    assert_eq!(parents(&parse_one_line(line)), vec![Some("toolu_agent")]);
}

const THINKING_BLOCK: &str = r#"{"type":"thinking","thinking":"weighing it"}"#;

fn kinds(events: &[AgentEvent]) -> Vec<&'static str> {
    events
        .iter()
        .map(|e| match e {
            AgentEvent::ToolUse { .. } => "tool_use",
            AgentEvent::Usage { .. } => "usage",
            AgentEvent::Result { .. } => "result",
            _ => "other",
        })
        .collect()
}

#[test]
fn a_sub_agent_usage_claimed_on_a_thinking_frame_follows_its_call() {
    let mut state = CcStreamState::default();
    let thinking = parse_line(
        &mut state,
        &streamed_frame("msg_t", THINKING_BLOCK, Some("toolu_agent")),
    );
    let mut call = parse_line(
        &mut state,
        &streamed_frame("msg_t", TOOL_BLOCK, Some("toolu_agent")),
    );
    call.extend(parse_line(
        &mut state,
        &task_notification("toolu_agent", None),
    ));

    assert!(kinds(&thinking).is_empty(), "got {thinking:?}");
    assert_eq!(kinds(&call), vec!["tool_use", "usage"]);
}

#[test]
fn a_held_sub_agent_usage_reports_when_the_stream_ends() {
    let mut state = CcStreamState::default();
    parse_line(
        &mut state,
        &streamed_frame("msg_t", THINKING_BLOCK, Some("toolu_agent")),
    );
    let end = parse_line(
        &mut state,
        r#"{"type":"result","subtype":"success","result":"done","duration_ms":1}"#,
    );
    let eof = state.release_held_usage();

    assert_eq!(kinds(&end), vec!["result"]);
    assert_eq!(kinds(&eof), vec!["usage"]);
}

#[test]
fn a_sub_agent_text_block_arrives_as_sub_agent_prose() {
    let mut state = CcStreamState::default();
    let sub = parse_line(
        &mut state,
        &streamed_frame("msg_sub", TEXT_BLOCK, Some("toolu_agent")),
    );

    assert!(
        !sub.iter().any(|e| matches!(e, AgentEvent::Message { .. })),
        "a sub-agent's text must not become parent prose, got {sub:?}"
    );
    assert!(sub.iter().any(|e| matches!(
        e,
        AgentEvent::SubAgentMessage { text, parent_tool_use_id }
            if text == "hi" && parent_tool_use_id == "toolu_agent"
    )));
}

#[test]
fn a_sub_agent_stream_event_does_not_touch_the_parent_message() {
    let mut state = CcStreamState::default();
    parse_line(&mut state, &message_start("msg_parent", 2, 0, 500));
    let sub_delta = parse_line(
        &mut state,
        &stream_event(
            r#"{"type":"message_delta","usage":{"output_tokens":999}}"#,
            Some("toolu_parent"),
        ),
    );
    let parent_end = parse_line(&mut state, &message_delta(2, 0, 500, 40));

    assert_eq!(usage_count(&sub_delta), 0);
    assert_eq!(usages(&parent_end), vec![(2, 0, 500, 40)]);
}

#[test]
fn a_message_delta_without_input_counts_keeps_the_start_counts() {
    let mut state = CcStreamState::default();
    parse_line(&mut state, &message_start("msg_lean", 3, 9_000, 120));
    let end = parse_line(
        &mut state,
        &stream_event(
            r#"{"type":"message_delta","usage":{"output_tokens":57}}"#,
            None,
        ),
    );

    assert_eq!(usages(&end), vec![(3, 9_000, 120, 57)]);
}

#[test]
fn parse_assistant_no_usage_block() {
    let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"hi"}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    assert!(matches!(&events[0], AgentEvent::Message { .. }));
}

#[test]
fn parse_assistant_skips_cc_own_api_error_banner() {
    let line = r#"{"type":"assistant","is_api_error_message":true,"message":{"role":"assistant","model":"<synthetic>","content":[{"type":"text","text":"API Error: Stream idle timeout - no chunks received"}],"usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#;
    assert!(
        parse_one_line(line).is_empty(),
        "CC's API-error banner must not become assistant text: the failure card already states it"
    );
}

#[test]
fn parse_assistant_skips_subagent_api_error_banner() {
    let line = r#"{"type":"assistant","is_api_error_message":true,"parent_tool_use_id":"toolu_1","message":{"role":"assistant","model":"<synthetic>","content":[{"type":"text","text":"API Error: Response stalled mid-stream. The response above may be incomplete."}]}}"#;
    assert!(parse_one_line(line).is_empty());
}

#[test]
fn parse_assistant_keeps_text_that_merely_looks_like_an_api_error() {
    let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"API Error: Stream idle timeout - no chunks received"}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::Message { text, .. } => {
            assert_eq!(text, "API Error: Stream idle timeout - no chunks received");
        }
        other => panic!("Expected Message, got {:?}", other),
    }
}

#[test]
fn parse_assistant_keeps_text_when_the_error_flag_is_false() {
    let line = r#"{"type":"assistant","is_api_error_message":false,"message":{"role":"assistant","content":[{"type":"text","text":"Reading the file."}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    assert!(matches!(&events[0], AgentEvent::Message { .. }));
}

#[test]
fn parse_legacy_tool_result() {
    let line = r#"{"type":"tool_result","content":"file contents here","is_error":false,"tool_use_id":"toolu_legacy"}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::ToolResult {
            output, status, id, ..
        } => {
            assert_eq!(output, "file contents here");
            assert_eq!(status, &ToolCallStatus::Success);
            assert_eq!(id, "toolu_legacy");
        }
        other => panic!("Expected ToolResult, got {:?}", other),
    }
}

#[test]
fn parse_legacy_tool_result_error() {
    let line = r#"{"type":"tool_result","content":"not found","is_error":true}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::ToolResult {
            output, status, id, ..
        } => {
            assert_eq!(output, "not found");
            assert_eq!(status, &ToolCallStatus::Error);
            assert!(id.is_empty());
        }
        other => panic!("Expected ToolResult, got {:?}", other),
    }
}

#[test]
fn a_replay_reads_the_input_its_uuid_names() {
    let reads = |line: &str| match parse_one_line(line).as_slice() {
        [AgentEvent::InputRead { input }] => input.to_string(),
        other => panic!("expected one read, got {other:?}"),
    };
    let text = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Also check the totals."}]},"uuid":"a1c239d7-468a-44a2-a7e9-94eccaf35e82","isReplay":true}"#;
    assert_eq!(reads(text), "a1c239d7-468a-44a2-a7e9-94eccaf35e82");
    let local_command = r#"{"type":"user","message":{"role":"user","content":"<command-name>/cost</command-name>\n            <command-message>cost</command-message>\n            <command-args></command-args>"},"uuid":"4918add5-c30c-48ed-abb6-c942627f825d","isReplay":true}"#;
    assert_eq!(reads(local_command), "4918add5-c30c-48ed-abb6-c942627f825d");
    let joined = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"say A"},{"type":"text","text":"say B"}]},"uuid":"0a336693-706e-47c2-9fbd-c45597b2c063","isReplay":true}"#;
    assert_eq!(reads(joined), "0a336693-706e-47c2-9fbd-c45597b2c063");
    let interrupted = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#;
    assert!(parse_one_line(interrupted).is_empty());
}

#[test]
fn a_replay_without_a_uuid_reads_nothing() {
    let line = r#"{"type":"user","message":{"role":"user","content":"say hi"},"isReplay":true}"#;
    assert!(parse_one_line(line).is_empty());
}

#[test]
fn a_tool_result_is_never_a_replay() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"Red","is_error":false}]},"isReplay":true}"#;
    assert!(matches!(
        parse_one_line(line).as_slice(),
        [AgentEvent::ToolResult { .. }]
    ));
}

#[test]
fn parse_user_tool_result() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"result text","is_error":false}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::ToolResult {
            output, status, id, ..
        } => {
            assert_eq!(output, "result text");
            assert_eq!(status, &ToolCallStatus::Success);
            assert_eq!(id, "tu_1");
        }
        other => panic!("Expected ToolResult, got {:?}", other),
    }
}

#[test]
fn parse_user_tool_result_error() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"permission denied","is_error":true}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::ToolResult {
            output, status, id, ..
        } => {
            assert_eq!(output, "permission denied");
            assert_eq!(status, &ToolCallStatus::Error);
            assert_eq!(id, "tu_1");
        }
        other => panic!("Expected ToolResult, got {:?}", other),
    }
}

#[test]
fn parse_user_multiple_tool_results() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"ok","is_error":false},{"type":"tool_result","tool_use_id":"tu_2","content":"also ok","is_error":false}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 2);
    assert!(matches!(&events[0], AgentEvent::ToolResult { .. }));
    assert!(matches!(&events[1], AgentEvent::ToolResult { .. }));
}

fn one_tool_result(line: &str) -> (String, ToolCallStatus, String) {
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1, "expected one event from {line}");
    match &events[0] {
        AgentEvent::ToolResult {
            output, status, id, ..
        } => (output.clone(), *status, id.clone()),
        other => panic!("Expected ToolResult, got {other:?}"),
    }
}

#[test]
fn parse_user_tool_result_joins_an_array_of_text_blocks() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":[{"type":"text","text":"Findings"},{"type":"text","text":"Nothing broke."}],"is_error":false}]}}"#;
    let (output, status, id) = one_tool_result(line);
    assert_eq!(output, "Findings\nNothing broke.");
    assert_eq!(status, ToolCallStatus::Success);
    assert_eq!(id, "tu_1");
}

#[test]
fn parse_legacy_tool_result_joins_an_array_of_text_blocks() {
    let line = r#"{"type":"tool_result","tool_use_id":"toolu_legacy","content":[{"type":"text","text":"first"},{"type":"text","text":"second"}],"is_error":false}"#;
    let (output, status, id) = one_tool_result(line);
    assert_eq!(output, "first\nsecond");
    assert_eq!(status, ToolCallStatus::Success);
    assert_eq!(id, "toolu_legacy");
}

#[test]
fn parse_tool_result_labels_an_image_without_inlining_its_data() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgoAAAANSUhEUg"}}],"is_error":false}]}}"#;
    let (output, ..) = one_tool_result(line);
    assert_eq!(output, "[image]");
    assert!(
        !output.contains("iVBORw0KGgo"),
        "base64 image data must never reach the event",
    );
}

#[test]
fn parse_tool_result_names_the_subject_of_a_reference_block() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":[{"type":"tool_reference","tool_name":"TaskOutput"}],"is_error":false}]}}"#;
    let (output, ..) = one_tool_result(line);
    assert_eq!(output, "[tool_reference: TaskOutput]");
}

#[test]
fn parse_tool_result_labels_an_unrecognised_block_rather_than_blanking() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":[{"type":"some_future_block"}],"is_error":false}]}}"#;
    let (output, ..) = one_tool_result(line);
    assert_eq!(output, "[some_future_block]");
}

#[test]
fn parse_tool_result_labels_a_typeless_block() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":[{"unexpected":true}],"is_error":false}]}}"#;
    let (output, ..) = one_tool_result(line);
    assert_eq!(output, "[unknown]");
}

#[test]
fn parse_tool_result_keeps_error_status_on_an_array_shape() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_9","content":[{"type":"text","text":"boom"}],"is_error":true}]}}"#;
    let (output, status, id) = one_tool_result(line);
    assert_eq!(output, "boom");
    assert_eq!(status, ToolCallStatus::Error);
    assert_eq!(id, "tu_9");
}

#[test]
fn parse_tool_result_with_no_content_is_empty() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","is_error":false}]}}"#;
    let (output, ..) = one_tool_result(line);
    assert!(output.is_empty());
}

#[test]
fn parse_tool_result_with_null_content_is_empty() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":null,"is_error":false}]}}"#;
    let (output, ..) = one_tool_result(line);
    assert!(output.is_empty());
}

#[test]
fn parse_tool_result_keeps_a_bare_string_array_element() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":["plain text","more"],"is_error":false}]}}"#;
    let (output, ..) = one_tool_result(line);
    assert_eq!(output, "plain text\nmore");
}

#[test]
fn parse_tool_result_labels_a_text_block_with_no_text() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":[{"type":"text"}],"is_error":false}]}}"#;
    let (output, ..) = one_tool_result(line);
    assert_eq!(output, "[text]");
}

#[test]
fn parse_tool_result_renders_an_unexpected_content_shape() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":{"unexpected":true},"is_error":false}]}}"#;
    let (output, ..) = one_tool_result(line);
    assert!(
        !output.is_empty(),
        "an object content must not read as empty"
    );
    assert!(output.contains("unexpected"));
}

#[test]
fn parse_tool_result_labels_an_unwrapped_image_block() {
    let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":{"type":"image","source":{"type":"base64","data":"iVBORw0KGgoAAAANSUhEUg"}},"is_error":false}]}}"#;
    let (output, ..) = one_tool_result(line);
    assert_eq!(output, "[image]");
    assert!(
        !output.contains("iVBORw0KGgo"),
        "an unwrapped image must not spill base64 either",
    );
}

#[test]
fn parse_user_non_tool_result_ignored() {
    let line =
        r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hello"}]}}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 0);
}

#[test]
fn parse_control_response_ignored() {
    let line =
        r#"{"type":"control_response","request_id":"abc-123","response":{"subtype":"success"}}"#;
    let events = parse_one_line(line);
    assert!(events.is_empty());
}

#[test]
fn billing_initialize_reads_only_its_own_effective_account() {
    let line = serde_json::json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": BILLING_INITIALIZE_REQUEST_ID,
            "response": {"account": {"apiProvider": "gateway", "email": "person@example.com"}}}
    });
    let events = parse_one_line(&line.to_string());
    match &events[..] {
        [AgentEvent::BillingObserved { attribution }] => {
            assert_eq!(attribution.provider_id(), "claude-gateway");
            assert!(!serde_json::to_string(attribution)
                .unwrap()
                .contains("person@"));
        }
        other => panic!("expected effective billing evidence, got {other:?}"),
    }
    let mut refused = line.clone();
    refused["response"]["subtype"] = "error".into();
    assert!(matches!(&parse_one_line(&refused.to_string())[..],
        [AgentEvent::BillingObserved { attribution }] if attribution.provider_id() == "unknown"));
    let mut unrelated = line;
    unrelated["response"]["request_id"] = "another-control-request".into();
    assert!(parse_one_line(&unrelated.to_string()).is_empty());
}

#[test]
fn first_party_billing_requires_status_in_either_reply_order_and_never_crosses_streams() {
    let initialize = serde_json::json!({"type":"control_response","response":{
        "request_id":BILLING_INITIALIZE_REQUEST_ID,"subtype":"success",
        "response":{"account":{"apiProvider":"firstParty","apiKeySource":"none","tokenSource":"claude-login"}}
    }}).to_string();
    let status = |extra: Option<serde_json::Value>| {
        let mut rows = vec![
            serde_json::json!({"label":"Version","value":"2.1.311"}),
            serde_json::json!({"label":"Session ID","value":"fixture-session"}),
            serde_json::json!({"label":"cwd","value":"/tmp/fixture"}),
        ];
        rows.extend(extra);
        serde_json::json!({"type":"control_response","response":{
            "request_id":BILLING_STATUS_REQUEST_ID,"subtype":"success",
            "response":{"sections":[{"title":"Session","rows":rows}]}
        }})
        .to_string()
    };
    let provider = |events: Vec<AgentEvent>| match events.last().unwrap() {
        AgentEvent::BillingObserved { attribution } => attribution.provider_id(),
        other => panic!("expected billing, got {other:?}"),
    };
    for status_first in [true, false] {
        let mut state = CcStreamState::default();
        let (first, second) = if status_first {
            (status(None), initialize.clone())
        } else {
            (initialize.clone(), status(None))
        };
        parse_line(&mut state, &first);
        assert_eq!(
            provider(parse_line(&mut state, &second)),
            "anthropic-subscription"
        );
        assert_eq!(
            provider(parse_line(
                &mut state,
                &status(Some(
                    serde_json::json!({"label":"Anthropic base URL","value":"https://example.com/private"})
                ))
            )),
            "unknown"
        );
    }
    assert_eq!(
        provider(parse_one_line(&initialize)),
        "unknown",
        "a new stream cannot inherit endpoint evidence"
    );
}

#[test]
fn parse_stream_event_emits_liveness() {
    let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}}"#;
    let events = parse_one_line(line);
    assert!(
        matches!(&events[..], [AgentEvent::StreamActivity]),
        "stream_event must yield a single StreamActivity liveness ping, got {:?}",
        events
    );
}

#[test]
fn parse_stream_event_extracts_thinking_delta_and_keeps_liveness() {
    let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me reason"}}}"#;
    let events = parse_one_line(line);
    match &events[..] {
        [AgentEvent::Thought { text }, AgentEvent::StreamActivity] => {
            assert_eq!(text, "Let me reason");
        }
        other => panic!("expected [Thought, StreamActivity], got {:?}", other),
    }
}

#[test]
fn parse_stream_event_thinking_delta_ignores_text_field() {
    let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","text":"wrong field"}}}"#;
    let events = parse_one_line(line);
    assert!(
        matches!(&events[..], [AgentEvent::StreamActivity]),
        "a thinking_delta with only a `text` field must yield liveness only, got {:?}",
        events
    );
}

#[test]
fn parse_stream_event_empty_thinking_delta_is_liveness_only() {
    let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":""}}}"#;
    let events = parse_one_line(line);
    assert!(
        matches!(&events[..], [AgentEvent::StreamActivity]),
        "empty thinking_delta must yield only StreamActivity, got {:?}",
        events
    );
}

fn assistant_thinking(model: &str, thinking: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "message": {
            "id": "msg_1",
            "model": model,
            "content": [{"type": "thinking", "thinking": thinking, "signature": "sig"}],
        },
    })
    .to_string()
}

fn messages(events: &[AgentEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Message { text, .. } | AgentEvent::ProgressNote { text } => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect()
}

const NOTE_MODEL: &str = "claude-opus-5-5";

fn thought_delta(text: &str) -> String {
    serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "thinking_delta", "thinking": text},
        },
    })
    .to_string()
}

fn model_message_start(model: &str) -> String {
    serde_json::json!({
        "type": "stream_event",
        "event": {"type": "message_start", "message": {"model": model}},
    })
    .to_string()
}

fn sub_agent_thinking(model: &str, thinking: &str) -> String {
    let mut frame: serde_json::Value =
        serde_json::from_str(&assistant_thinking(model, thinking)).expect("the helper writes JSON");
    frame["parent_tool_use_id"] = "toolu_parent".into();
    frame.to_string()
}

#[test]
fn an_empty_thinking_block_never_proves_notes() {
    let mut state = CcStreamState::default();
    for text in [
        "",
        "   ",
        "This part of the response was interrupted before it finished.",
    ] {
        let events = parse_line(&mut state, &assistant_thinking(NOTE_MODEL, text));
        assert!(events.is_empty(), "{text:?}: {events:?}");
    }
    assert!(!state.take_promotion());
    parse_line(&mut state, &model_message_start(NOTE_MODEL));
    assert!(matches!(
        &parse_line(&mut state, &thought_delta("x"))[..],
        [AgentEvent::Thought { .. }, AgentEvent::StreamActivity]
    ));
}

#[test]
fn the_first_note_promotes_without_a_second_copy() {
    for model in [NOTE_MODEL, "claude-fable-5-1"] {
        let mut state = CcStreamState::default();
        let events = parse_line(&mut state, &assistant_thinking(model, "  Found it.  "));
        assert!(events.is_empty(), "{model}: {events:?}");
        assert!(state.take_promotion(), "{model}");
        assert!(!state.take_promotion(), "{model}");
    }
}

#[test]
fn a_proven_note_is_a_progress_note_and_stays_proven() {
    let mut state = CcStreamState::default();
    parse_line(&mut state, &assistant_thinking(NOTE_MODEL, "First."));
    let events = parse_line(&mut state, &assistant_thinking(NOTE_MODEL, ""));
    assert!(events.is_empty(), "{events:?}");
    let events = parse_line(&mut state, &assistant_thinking(NOTE_MODEL, "  Found it.  "));
    assert!(
        matches!(&events[..], [AgentEvent::ProgressNote { text }] if text == "Found it."),
        "{events:?}"
    );
}

#[test]
fn thinking_from_other_models_never_proves_notes() {
    let mut state = CcStreamState::default();
    for model in ["claude-opus-5", "claude-sonnet-5", "claude-haiku-4-5"] {
        let events = parse_line(&mut state, &assistant_thinking(model, "reasoning"));
        assert!(messages(&events).is_empty(), "{model}");
    }
    assert!(!state.take_promotion());
}

#[test]
fn a_sub_agent_note_promotes_and_still_shows() {
    let mut state = CcStreamState::default();
    let events = parse_line(&mut state, &sub_agent_thinking(NOTE_MODEL, "Reading."));
    assert!(
        matches!(&events[..], [AgentEvent::SubAgentMessage { text, .. }] if text == "Reading."),
        "{events:?}"
    );
    assert!(state.take_promotion());
}

#[test]
fn a_note_shows_once_across_its_delta_and_frame() {
    let mut state = CcStreamState::default();
    let mut shown = Vec::new();
    for note in ["First.", "Second."] {
        let lines = [
            model_message_start(NOTE_MODEL),
            thought_delta(note),
            assistant_thinking(NOTE_MODEL, note),
        ];
        for line in &lines {
            for event in parse_line(&mut state, line) {
                match event {
                    AgentEvent::Thought { text } | AgentEvent::ProgressNote { text } => {
                        shown.push(text)
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(shown, ["First.", "Second."]);
}

#[test]
fn parse_result() {
    let line = r#"{"type":"result","result":"Done.","duration_ms":1234}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::Result {
            text,
            duration_ms,
            error,
            ..
        } => {
            assert_eq!(text, "Done.");
            assert_eq!(*duration_ms, 1234);
            assert!(error.is_none(), "success result has no error field");
        }
        other => panic!("Expected Result, got {:?}", other),
    }
}

#[test]
fn review_structured_result_reaches_the_shared_verdict_verifier() {
    use crate::engine::review_verdict::{verify_review_verdict, VerdictOutcome};

    let line = r#"{"type":"result","subtype":"success","result":"","structured_output":{"status":"reviewed","summary":"Clean","changed_files":["src/lib.rs"],"findings":[]}}"#;
    let mut state = CcStreamState::for_session(true);
    let events = parse_line(&mut state, line);
    let [AgentEvent::Result {
        text, error: None, ..
    }] = events.as_slice()
    else {
        panic!("expected a successful review result, got {events:?}");
    };
    assert!(matches!(
        verify_review_verdict(text, &["src/lib.rs".into()]),
        VerdictOutcome::Reviewed(_)
    ));
    assert!(matches!(
        verify_review_verdict(text, &["src/lib.rs".into(), "src/main.rs".into()]),
        VerdictOutcome::NoVerdict { .. }
    ));
    assert!(matches!(
        parse_one_line(line).as_slice(),
        [AgentEvent::Result { text, .. }] if text.is_empty()
    ));
}

#[test]
fn review_structured_result_keeps_plain_text_when_null_or_failed() {
    let mut state = CcStreamState::for_session(true);
    let null = r#"{"type":"result","subtype":"success","result":"Plain verdict","structured_output":null}"#;
    assert!(matches!(
        parse_line(&mut state, null).as_slice(),
        [AgentEvent::Result { text, error: None, .. }] if text == "Plain verdict"
    ));
    let failed = r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error: Stream interrupted","structured_output":{"summary":"Not a verdict"}}"#;
    assert!(matches!(
        parse_line(&mut state, failed).as_slice(),
        [AgentEvent::Result { text, error: Some(error), .. }]
            if text == "API Error: Stream interrupted" && error == text
    ));
}

#[test]
fn parse_result_error_during_execution_carries_error() {
    let line = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"","duration_ms":2300,"errors":["Stream interrupted: connection reset"]}"#;
    let events = parse_one_line(line);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::Result {
            text,
            duration_ms,
            error,
            ..
        } => {
            assert_eq!(text, "");
            assert_eq!(*duration_ms, 2300);
            assert_eq!(
                error.as_deref(),
                Some("Stream interrupted: connection reset")
            );
        }
        other => panic!("Expected Result, got {:?}", other),
    }
}

#[test]
fn parse_result_error_max_turns_falls_back_to_subtype() {
    let line = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"","duration_ms":42000}"#;
    let events = parse_one_line(line);
    match &events[0] {
        AgentEvent::Result { error, .. } => {
            assert_eq!(
                error.as_deref(),
                Some("error_max_turns"),
                "no errors[] present — subtype is the user-facing reason"
            );
        }
        other => panic!("Expected Result, got {:?}", other),
    }
}

#[test]
fn parse_result_joins_multiple_errors() {
    let line = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"","duration_ms":100,"errors":["upstream 503","retry exhausted"]}"#;
    let events = parse_one_line(line);
    match &events[0] {
        AgentEvent::Result { error, .. } => {
            assert_eq!(error.as_deref(), Some("upstream 503; retry exhausted"));
        }
        other => panic!("Expected Result, got {:?}", other),
    }
}

#[test]
fn parse_result_success_with_subtype_has_no_error() {
    let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"All good.","duration_ms":1500}"#;
    let events = parse_one_line(line);
    match &events[0] {
        AgentEvent::Result { text, error, .. } => {
            assert_eq!(text, "All good.");
            assert!(error.is_none());
        }
        other => panic!("Expected Result, got {:?}", other),
    }
}

#[test]
fn parse_result_is_error_with_success_subtype_yields_no_error() {
    let line =
        r#"{"type":"result","subtype":"success","is_error":true,"result":"","duration_ms":100}"#;
    let events = parse_one_line(line);
    match &events[0] {
        AgentEvent::Result { error, .. } => {
            assert!(
                error.is_none(),
                "is_error:true + subtype:success + no errors[] carries no usable \
                 failure reason — must be None so a successful turn isn't flipped \
                 to Failed with a fabricated 'Unknown error'; got {:?}",
                error
            );
        }
        other => panic!("Expected Result, got {:?}", other),
    }
}

#[test]
fn parse_result_is_error_with_success_subtype_and_text_yields_no_error() {
    let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"Done — changes committed.","duration_ms":100}"#;
    let events = parse_one_line(line);
    match &events[0] {
        AgentEvent::Result { text, error, .. } => {
            assert_eq!(text, "Done — changes committed.");
            assert!(
                error.is_none(),
                "a successful turn with real output must not carry an error; got {:?}",
                error
            );
        }
        other => panic!("Expected Result, got {:?}", other),
    }
}

#[test]
fn parse_result_is_error_success_subtype_preserves_api_error_result_text() {
    let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error: Stream idle timeout - partial response received","duration_ms":100}"#;
    let events = parse_one_line(line);
    match &events[0] {
        AgentEvent::Result { error, .. } => {
            assert_eq!(
                error.as_deref(),
                Some("API Error: Stream idle timeout - partial response received"),
                "a genuine upstream drop (result text starts with `API Error`) must \
                 stay Failed with the real error text"
            );
        }
        other => panic!("Expected Result, got {:?}", other),
    }
}

#[test]
fn parse_result_is_error_success_subtype_ignores_incidental_api_error_mention() {
    let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"Fixed the api error handling in client.ts.","duration_ms":100}"#;
    let events = parse_one_line(line);
    match &events[0] {
        AgentEvent::Result { error, .. } => {
            assert!(
                error.is_none(),
                "an incidental mid-sentence 'api error' mention is not CC's error \
                 message — must stay None; got {:?}",
                error
            );
        }
        other => panic!("Expected Result, got {:?}", other),
    }
}

#[test]
fn parse_result_is_error_with_no_subtype_and_no_errors_yields_no_error() {
    let line = r#"{"type":"result","is_error":true,"result":"","duration_ms":100}"#;
    let events = parse_one_line(line);
    match &events[0] {
        AgentEvent::Result { error, .. } => {
            assert!(
                error.is_none(),
                "is_error:true with no subtype and no errors[] carries no usable \
                 reason — must be None; got {:?}",
                error
            );
        }
        other => panic!("Expected Result, got {:?}", other),
    }
}

fn turn_result_error(assistant_lines: &[&str], result_line: &str) -> Option<String> {
    let mut state = CcStreamState::default();
    for line in assistant_lines {
        parse_line(&mut state, line);
    }
    match parse_line(&mut state, result_line).pop() {
        Some(AgentEvent::Result { error, .. }) => error,
        other => panic!("Expected Result, got {:?}", other),
    }
}

const SPEND_CAP_BANNER: &str = r#"{"type":"assistant","is_api_error_message":true,"error":"rate_limit","message":{"role":"assistant","model":"<synthetic>","content":[{"type":"text","text":"spend limit reached (daily) - raise your cap"}]}}"#;
const SPEND_CAP_RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"spend limit reached (daily) - raise your cap","duration_ms":100}"#;

#[test]
fn turn_ending_on_api_error_banner_fails_with_its_text() {
    assert_eq!(
        turn_result_error(&[SPEND_CAP_BANNER], SPEND_CAP_RESULT).as_deref(),
        Some("spend limit reached (daily) - raise your cap"),
    );
}

fn recorded_failure(typed: &str, text: &str, status: &str) -> (String, Option<ProviderError>) {
    let banner = format!(
        r#"{{"type":"assistant","is_api_error_message":true,{typed},"message":{{"role":"assistant","model":"<synthetic>","content":[{{"type":"text","text":"{text}"}}]}}}}"#
    );
    let result = format!(
        r#"{{"type":"result","subtype":"success","is_error":true,"api_error_status":{status},"terminal_reason":"api_error","result":"{text}"}}"#
    );
    let mut state = CcStreamState::default();
    parse_line(&mut state, &banner);
    match parse_line(&mut state, &result).pop() {
        Some(AgentEvent::Result {
            error: Some(error),
            provider_error,
            ..
        }) => (error, provider_error),
        other => panic!("Expected a failed Result, got {other:?}"),
    }
}

#[test]
fn recorded_api_errors_keep_their_type_and_class() {
    use crate::engine::model_reachability::model_is_unreachable;
    let rows = [
        (
            r#""error":"server_error","api_error":"connection_failed""#,
            "API Error: Connection refused — a firewall or proxy may be blocking it (ECONNREFUSED)",
            "null",
            Some(("connection_failed", None)),
            true,
        ),
        (
            r#""error":"server_error""#,
            "Request timed out. If the API is slow to answer, or a proxy or gateway holds responses, set API_TIMEOUT_MS above 4000.",
            "null",
            Some(("server_error", None)),
            true,
        ),
        (
            r#""error":"server_error","api_error_status":502,"api_error_type":"api_error""#,
            "API Error: 502 msg. This is a server-side issue, usually temporary — try again in a moment.",
            "502",
            Some(("server_error", Some(502))),
            true,
        ),
        (
            r#""error":"unknown","api_error_status":408,"api_error_type":"timeout_error""#,
            "API Error: 408 msg",
            "408",
            Some(("timeout_error", Some(408))),
            true,
        ),
        (
            r#""error":"server_error","api_error":"tls_untrusted_ca""#,
            "API Error: Unable to connect to API: Self-signed certificate detected (DEPTH_ZERO_SELF_SIGNED_CERT).",
            "null",
            Some(("tls_untrusted_ca", None)),
            false,
        ),
        (
            r#""error":"authentication_failed","api_error_status":401,"api_error_type":"api_error""#,
            "Failed to authenticate. API Error: 401 msg",
            "401",
            Some(("authentication_failed", Some(401))),
            false,
        ),
        (
            r#""error":"rate_limit","api_error_status":429,"api_error_type":"api_error""#,
            "API Error: Request rejected (429) · msg",
            "429",
            Some(("rate_limit", Some(429))),
            false,
        ),
        (
            r#""error":"unknown""#,
            "API Error: API returned an empty or malformed response (HTTP 200) — check for a proxy or gateway intercepting the request.",
            "null",
            None,
            false,
        ),
    ];
    for (typed, text, status, expected, unreachable) in rows {
        let (error, provider_error) = recorded_failure(typed, text, status);
        assert_eq!(error, text);
        assert_eq!(
            provider_error.as_ref().map(|e| (e.code.as_str(), e.status)),
            expected,
            "{text}"
        );
        assert_eq!(
            model_is_unreachable(&error, provider_error.as_ref()),
            unreachable,
            "{text}"
        );
    }
}

#[test]
fn api_error_banner_followed_by_prose_does_not_fail() {
    let prose = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Recovered."}]}}"#;
    let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"Recovered.","duration_ms":100}"#;
    assert_eq!(turn_result_error(&[SPEND_CAP_BANNER, prose], result), None);
}

#[test]
fn sub_agent_api_error_banner_does_not_fail_the_turn() {
    let banner = r#"{"type":"assistant","is_api_error_message":true,"parent_tool_use_id":"toolu_1","message":{"role":"assistant","model":"<synthetic>","content":[{"type":"text","text":"API Error: 500"}]}}"#;
    let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"Done.","duration_ms":100}"#;
    assert_eq!(turn_result_error(&[banner], result), None);
}

#[test]
fn api_error_banner_does_not_leak_into_the_next_turn() {
    let mut state = CcStreamState::default();
    parse_line(&mut state, SPEND_CAP_BANNER);
    parse_line(&mut state, SPEND_CAP_RESULT);
    let next = parse_line(
        &mut state,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"Fine.","duration_ms":100}"#,
    );
    assert!(matches!(
        next.last(),
        Some(AgentEvent::Result { error: None, .. })
    ));
}

#[test]
fn parse_empty_line() {
    assert!(parse_one_line("").is_empty());
    assert!(parse_one_line("   ").is_empty());
    assert!(parse_one_line("\n").is_empty());
}

#[test]
fn parse_invalid_json() {
    assert!(parse_one_line("not json at all").is_empty());
}

#[test]
fn parse_unknown_type_logged() {
    let line = r#"{"type":"something_new","data":"test"}"#;
    let events = parse_one_line(line);
    assert!(events.is_empty());
}

#[test]
fn parse_full_cc_session() {
    let lines = [
        r#"{"type":"system","subtype":"init","session_id":"sess-1","tools":[]}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_start"}}"#,
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Reading file."},{"type":"tool_use","id":"tu_1","name":"Read","input":{"file_path":"/tmp/x"}}]}}"#,
        r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"file contents","is_error":false}]}}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_delta"}}"#,
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Here are the contents."}]}}"#,
        r#"{"type":"result","result":"Here are the contents.","duration_ms":5000}"#,
    ];

    let mut state = CcStreamState::default();
    let all_events: Vec<AgentEvent> = lines
        .iter()
        .flat_map(|l| parse_line(&mut state, l))
        .collect();

    assert!(
        matches!(&all_events[0], AgentEvent::Init { session_id, .. } if session_id == "sess-1")
    );
    assert!(matches!(&all_events[1], AgentEvent::StreamActivity));
    assert!(matches!(&all_events[2], AgentEvent::Message { text, .. } if text == "Reading file."));
    assert!(matches!(&all_events[3], AgentEvent::ToolUse { name, .. } if name == "Read"));
    assert!(
        matches!(&all_events[4], AgentEvent::ToolResult { output, status, .. } if output == "file contents" && status == &ToolCallStatus::Success)
    );
    assert!(matches!(&all_events[5], AgentEvent::StreamActivity));
    assert!(
        matches!(&all_events[6], AgentEvent::Message { text, .. } if text == "Here are the contents.")
    );
    assert!(matches!(
        &all_events[7],
        AgentEvent::Result {
            duration_ms: 5000,
            error: None,
            ..
        }
    ));
    assert_eq!(all_events.len(), 8);
}

#[test]
fn parse_line_ignores_hook_system_events() {
    let hook_started =
        r#"{"type":"system","subtype":"hook_started","hook_id":"abc","session_id":"s1"}"#;
    let hook_response = r#"{"type":"system","subtype":"hook_response","hook_id":"abc","session_id":"s1","output":"{}"}"#;
    let hook_progress =
        r#"{"type":"system","subtype":"hook_progress","hook_id":"abc","session_id":"s1"}"#;

    assert!(
        parse_one_line(hook_started).is_empty(),
        "hook_started should not produce Init"
    );
    assert!(
        parse_one_line(hook_response).is_empty(),
        "hook_response should not produce Init"
    );
    assert!(
        parse_one_line(hook_progress).is_empty(),
        "hook_progress should not produce Init"
    );
}

#[test]
fn parse_line_extracts_init_from_system_init_event() {
    let init = r#"{"type":"system","subtype":"init","session_id":"s1","model":"opus","slash_commands":["compact","commit","review"],"skills":["commit","review"]}"#;
    let events = parse_one_line(init);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AgentEvent::Init {
            session_id,
            model,
            slash_commands,
            skills,
            ..
        } => {
            assert_eq!(session_id, "s1");
            assert_eq!(model.as_deref(), Some("opus"));
            assert_eq!(
                slash_commands,
                &vec![
                    "compact".to_string(),
                    "commit".to_string(),
                    "review".to_string()
                ]
            );
            assert_eq!(skills, &vec!["commit".to_string(), "review".to_string()]);
        }
        other => panic!("Expected Init, got {:?}", other),
    }
}

fn sub_agent_frame(
    message_id: &str,
    model: &str,
    parent_tool_use_id: &str,
    block: &str,
    (input, cache_read, cache_creation, output): (u64, u64, u64, u64),
) -> String {
    format!(
        r#"{{"type":"assistant","parent_tool_use_id":"{parent_tool_use_id}","message":{{"id":"{message_id}","role":"assistant","model":"{model}","content":[{block}],"usage":{{"input_tokens":{input},"cache_read_input_tokens":{cache_read},"cache_creation_input_tokens":{cache_creation},"output_tokens":{output}}}}}}}"#
    )
}

fn task_notification(tool_use_id: &str, output_file: Option<&str>) -> String {
    match output_file {
        Some(path) => serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "agent_task_1",
            "tool_use_id": tool_use_id,
            "status": "completed",
            "output_file": path,
        })
        .to_string(),
        None => serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "agent_task_1",
            "tool_use_id": tool_use_id,
            "status": "completed",
        })
        .to_string(),
    }
}

#[test]
fn sub_agent_records_final_output_tokens_once_across_frames_not_early_or_summed() {
    // Sanitized regression fixture: same subagent API call arrives with an early
    // output count of 8 and a later frame with the final count of 1,464.
    // Lucidos must record 1,464 once, not 8 or 1,472.
    let mut state = CcStreamState::default();
    let early = sub_agent_frame(
        "msg_sub_regress",
        "claude-haiku-4-5-20251001",
        "toolu_agent_1",
        TOOL_BLOCK,
        (3, 12_000, 4_500, 8),
    );
    let final_frame = sub_agent_frame(
        "msg_sub_regress",
        "claude-haiku-4-5-20251001",
        "toolu_agent_1",
        TEXT_BLOCK,
        (3, 12_000, 4_500, 1_464),
    );
    let done = r#"{"type":"result","subtype":"success","result":"done","duration_ms":50}"#;

    let mut all = parse_line(&mut state, &early);
    all.extend(parse_line(&mut state, &final_frame));
    all.extend(parse_line(&mut state, done));
    all.extend(state.release_held_usage());

    assert_eq!(usages(&all), vec![(3, 12_000, 4_500, 1_464)]);
    assert_eq!(usage_models(&all), vec![Some("claude-haiku-4-5-20251001")]);
    let usage_event = all
        .iter()
        .find(|e| matches!(e, AgentEvent::Usage { .. }))
        .expect("expected one Usage event");
    match usage_event {
        AgentEvent::Usage {
            parent_tool_use_id,
            api_call_id,
            output_tokens,
            ..
        } => {
            assert_eq!(parent_tool_use_id.as_deref(), Some("toolu_agent_1"));
            assert_eq!(api_call_id.as_deref(), Some("msg_sub_regress"));
            assert_eq!(*output_tokens, 1_464);
        }
        _ => unreachable!(),
    }
}

#[test]
fn sub_agent_upgrades_early_stdout_usage_from_task_notification_transcript() {
    // Real Claude Code 2.1.x stream shape: stdout subagent assistant frames carry
    // only the message_start placeholder output_tokens (e.g. 8), while the
    // task_notification's output_file transcript holds the final usage (1,464).
    let dir = tempfile::tempdir().unwrap();
    let transcript_path = dir.path().join("agent-sub1.jsonl");
    let transcript = [
        r#"{"type":"user","isSidechain":true,"message":{"role":"user","content":"inspect"}}"#,
        r#"{"type":"assistant","isSidechain":true,"message":{"id":"msg_sub_regress","model":"claude-haiku-4-5-20251001","stop_reason":"tool_use","content":[{"type":"thinking","thinking":""}],"usage":{"input_tokens":3,"cache_read_input_tokens":12000,"cache_creation_input_tokens":4500,"cache_creation":{"ephemeral_1h_input_tokens":4500,"ephemeral_5m_input_tokens":0},"output_tokens":1464}}}"#,
        r#"{"type":"assistant","isSidechain":true,"message":{"id":"msg_sub_regress","model":"claude-haiku-4-5-20251001","stop_reason":"tool_use","content":[{"type":"tool_use","id":"toolu_1","name":"Read","input":{}}],"usage":{"input_tokens":3,"cache_read_input_tokens":12000,"cache_creation_input_tokens":4500,"cache_creation":{"ephemeral_1h_input_tokens":4500,"ephemeral_5m_input_tokens":0},"output_tokens":1464}}}"#,
        r#"{"type":"assistant","isSidechain":true,"message":{"id":"msg_sub_text_only","model":"claude-haiku-4-5-20251001","stop_reason":"end_turn","content":[{"type":"text","text":"summary"}],"usage":{"input_tokens":2,"cache_read_input_tokens":16500,"cache_creation_input_tokens":100,"output_tokens":312}}}"#,
        r#"{"type":"assistant","isSidechain":true,"isApiErrorMessage":true,"message":{"id":"msg_err","model":"<synthetic>","content":[{"type":"text","text":"API Error"}],"usage":{"input_tokens":0,"output_tokens":0}}}"#,
    ]
    .join("\n");
    std::fs::write(&transcript_path, transcript).unwrap();

    let mut state = CcStreamState::default();
    let early = sub_agent_frame(
        "msg_sub_regress",
        "claude-haiku-4-5-20251001",
        "toolu_agent_1",
        TOOL_BLOCK,
        (3, 12_000, 4_500, 8),
    );
    let early_text_only = sub_agent_frame(
        "msg_sub_text_only",
        "claude-haiku-4-5-20251001",
        "toolu_agent_1",
        TEXT_BLOCK,
        (2, 16_500, 100, 3),
    );
    let notify = task_notification("toolu_agent_1", Some(transcript_path.to_str().unwrap()));
    let done = r#"{"type":"result","subtype":"success","result":"done","duration_ms":50}"#;

    let mut all = parse_line(&mut state, &early);
    all.extend(parse_line(&mut state, &early_text_only));
    all.extend(parse_line(&mut state, &notify));
    all.extend(state.resolve_pending_transcript_flushes());
    all.extend(parse_line(&mut state, done));

    assert_eq!(
        usages(&all),
        vec![(3, 12_000, 4_500, 1_464), (2, 16_500, 100, 312)]
    );
    assert_eq!(cache_creation_1h(&all), vec![Some(4_500), None]);
    assert_eq!(
        usage_models(&all),
        vec![
            Some("claude-haiku-4-5-20251001"),
            Some("claude-haiku-4-5-20251001")
        ]
    );
    let usage_calls: Vec<_> = all
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Usage {
                parent_tool_use_id,
                api_call_id,
                ..
            } => Some((parent_tool_use_id.as_deref(), api_call_id.as_deref())),
            _ => None,
        })
        .collect();
    assert_eq!(
        usage_calls,
        vec![
            (Some("toolu_agent_1"), Some("msg_sub_regress")),
            (Some("toolu_agent_1"), Some("msg_sub_text_only")),
        ]
    );
}

#[test]
fn interleaved_sub_agents_do_not_overwrite_each_other_or_parent() {
    let dir = tempfile::tempdir().unwrap();
    let path_a = dir.path().join("agent-a.jsonl");
    let path_b = dir.path().join("agent-b.jsonl");
    std::fs::write(
        &path_a,
        r#"{"type":"assistant","message":{"id":"msg_a1","model":"claude-haiku-4-5-20251001","content":[{"type":"tool_use","id":"t1","name":"Read","input":{}}],"usage":{"input_tokens":1,"cache_read_input_tokens":1000,"cache_creation_input_tokens":100,"output_tokens":500}}}"#,
    )
    .unwrap();
    std::fs::write(
        &path_b,
        r#"{"type":"assistant","message":{"id":"msg_b1","model":"claude-sonnet-5","content":[{"type":"tool_use","id":"t2","name":"Grep","input":{}}],"usage":{"input_tokens":4,"cache_read_input_tokens":2000,"cache_creation_input_tokens":200,"output_tokens":900}}}"#,
    )
    .unwrap();

    let mut state = CcStreamState::default();
    parse_line(&mut state, &message_start("msg_parent", 2, 500, 1_000));
    parse_line(
        &mut state,
        &sub_agent_frame(
            "msg_a1",
            "claude-haiku-4-5-20251001",
            "toolu_a",
            TOOL_BLOCK,
            (1, 1_000, 100, 5),
        ),
    );
    parse_line(
        &mut state,
        &sub_agent_frame(
            "msg_b1",
            "claude-sonnet-5",
            "toolu_b",
            TOOL_BLOCK,
            (4, 2_000, 200, 7),
        ),
    );
    let mut flushed_a = parse_line(
        &mut state,
        &task_notification("toolu_a", Some(path_a.to_str().unwrap())),
    );
    flushed_a.extend(state.resolve_pending_transcript_flushes());
    let parent_end = parse_line(&mut state, &message_delta(2, 500, 1_000, 222));
    let mut flushed_b = parse_line(
        &mut state,
        &task_notification("toolu_b", Some(path_b.to_str().unwrap())),
    );
    flushed_b.extend(state.resolve_pending_transcript_flushes());

    assert_eq!(usages(&flushed_a), vec![(1, 1_000, 100, 500)]);
    assert_eq!(
        usage_models(&flushed_a),
        vec![Some("claude-haiku-4-5-20251001")]
    );
    assert_eq!(usages(&parent_end), vec![(2, 500, 1_000, 222)]);
    assert_eq!(usages(&flushed_b), vec![(4, 2_000, 200, 900)]);
    assert_eq!(usage_models(&flushed_b), vec![Some("claude-sonnet-5")]);
}

#[test]
fn sub_agent_retains_best_observed_usage_when_transcript_is_unavailable() {
    let mut state = CcStreamState::default();
    parse_line(
        &mut state,
        &sub_agent_frame(
            "msg_sub_fallback",
            "claude-haiku-4-5-20251001",
            "toolu_agent_missing",
            TOOL_BLOCK,
            (2, 5_000, 300, 8),
        ),
    );
    parse_line(
        &mut state,
        &sub_agent_frame(
            "msg_sub_fallback",
            "claude-haiku-4-5-20251001",
            "toolu_agent_missing",
            TEXT_BLOCK,
            (2, 5_000, 300, 42),
        ),
    );
    let mut flushed = parse_line(
        &mut state,
        &task_notification(
            "toolu_agent_missing",
            Some("/nonexistent/path/subagent.jsonl"),
        ),
    );
    flushed.extend(state.resolve_pending_transcript_flushes());

    assert_eq!(usages(&flushed), vec![(2, 5_000, 300, 42)]);
}

#[test]
fn resumed_sub_agent_transcript_does_not_re_report_previous_turns_calls() {
    let dir = tempfile::tempdir().unwrap();
    let transcript_path = dir.path().join("agent-resumed.jsonl");
    let turn1_line = r#"{"type":"assistant","message":{"id":"msg_turn1","model":"claude-haiku-4-5-20251001","content":[{"type":"text","text":"part 1"}],"usage":{"input_tokens":2,"cache_read_input_tokens":1000,"cache_creation_input_tokens":500,"output_tokens":250}}}"#;
    std::fs::write(&transcript_path, format!("{turn1_line}\n")).unwrap();

    // Process 1 runs turn 1 of the sub-agent.
    let mut proc1 = CcStreamState::default();
    parse_line(
        &mut proc1,
        &sub_agent_frame(
            "msg_turn1",
            "claude-haiku-4-5-20251001",
            "toolu_a",
            TEXT_BLOCK,
            (2, 1_000, 500, 3),
        ),
    );
    let mut t1 = parse_line(
        &mut proc1,
        &task_notification("toolu_a", Some(transcript_path.to_str().unwrap())),
    );
    t1.extend(proc1.resolve_pending_transcript_flushes());

    // Process 2 restarts with `--resume` (fresh CcStreamState) and resumes
    // the same sub-agent; the transcript still holds turn 1 plus turn 2.
    let turn2_line = r#"{"type":"assistant","message":{"id":"msg_turn2","model":"claude-haiku-4-5-20251001","content":[{"type":"text","text":"part 2"}],"usage":{"input_tokens":3,"cache_read_input_tokens":1500,"cache_creation_input_tokens":100,"output_tokens":400}}}"#;
    std::fs::write(&transcript_path, format!("{turn1_line}\n{turn2_line}\n")).unwrap();

    let mut proc2 = CcStreamState::default();
    parse_line(
        &mut proc2,
        &sub_agent_frame(
            "msg_turn2",
            "claude-haiku-4-5-20251001",
            "toolu_a_resume",
            TEXT_BLOCK,
            (3, 1_500, 100, 4),
        ),
    );
    let mut t2 = parse_line(
        &mut proc2,
        &task_notification("toolu_a_resume", Some(transcript_path.to_str().unwrap())),
    );
    t2.extend(proc2.resolve_pending_transcript_flushes());

    assert_eq!(usages(&t1), vec![(2, 1_000, 500, 250)]);
    assert_eq!(usages(&t2), vec![(3, 1_500, 100, 400)]);
}

#[test]
fn non_sub_agent_task_notification_ignores_output_file() {
    // A background Bash task emits `task_notification` with its raw stdout
    // log in `output_file`. Even if that log contains JSON shaped like an
    // assistant message, no Usage event may be fabricated.
    let dir = tempfile::tempdir().unwrap();
    let bash_log = dir.path().join("bash-task.output");
    std::fs::write(
        &bash_log,
        r#"{"type":"assistant","message":{"id":"msg_fake_from_bash","model":"claude-sonnet-5","content":[{"type":"text","text":"printed by test"}],"usage":{"input_tokens":500,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":999}}}"#,
    )
    .unwrap();

    let mut state = CcStreamState::default();
    let mut events = parse_line(
        &mut state,
        &task_notification("toolu_bash_bg", Some(bash_log.to_str().unwrap())),
    );
    events.extend(state.resolve_pending_transcript_flushes());

    assert!(usages(&events).is_empty());
}

#[test]
fn tool_result_and_turn_result_before_task_notification_keep_transcript_upgrade() {
    // Both a parent `tool_result` (foreground or background launch) and a
    // turn `result` (background agent finishing in a later turn) can arrive
    // before `task_notification`. Neither may lock in placeholder tokens.
    let dir = tempfile::tempdir().unwrap();
    let transcript_path = dir.path().join("agent-late.jsonl");
    std::fs::write(
        &transcript_path,
        r#"{"type":"assistant","message":{"id":"msg_late","model":"claude-haiku-4-5-20251001","content":[{"type":"text","text":"done"}],"usage":{"input_tokens":3,"cache_read_input_tokens":12000,"cache_creation_input_tokens":4500,"output_tokens":1464}}}"#,
    )
    .unwrap();

    let mut state = CcStreamState::default();
    let early = sub_agent_frame(
        "msg_late",
        "claude-haiku-4-5-20251001",
        "toolu_bg_agent",
        TOOL_BLOCK,
        (3, 12_000, 4_500, 8),
    );
    let parent_tool_result = r#"{"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_bg_agent","content":"Async agent launched"}]}}"#;
    let turn_result =
        r#"{"type":"result","subtype":"success","result":"waiting","duration_ms":20}"#;
    let notify = task_notification("toolu_bg_agent", Some(transcript_path.to_str().unwrap()));

    let mut before_notify = parse_line(&mut state, &early);
    before_notify.extend(parse_line(&mut state, parent_tool_result));
    before_notify.extend(parse_line(&mut state, turn_result));
    assert!(usages(&before_notify).is_empty());

    let mut at_notify = parse_line(&mut state, &notify);
    at_notify.extend(state.resolve_pending_transcript_flushes());
    assert_eq!(usages(&at_notify), vec![(3, 12_000, 4_500, 1_464)]);
}
