use super::*;
use crate::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
};

fn agent_headers(thread_id: Option<Uuid>) -> HeaderMap {
    init_agent_origin_secret("harden-test-secret".to_string());
    let mut h = HeaderMap::new();
    let token = mint_agent_origin_token(thread_id, 0, None)
        .expect("the secret is installed above, so minting cannot fail");
    h.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
    h
}

#[test]
fn only_the_threads_own_agent_may_reach_its_background_tasks() {
    let mine = Uuid::new_v4();
    let theirs = Uuid::new_v4();
    assert!(require_own_thread_agent(&agent_headers(Some(mine)), mine).is_ok());

    for (label, headers) in [
        ("another thread's agent", agent_headers(Some(theirs))),
        ("a subprocess with no thread", agent_headers(None)),
        ("a caller with no token", HeaderMap::new()),
    ] {
        let refused = require_own_thread_agent(&headers, mine)
            .expect_err(&format!("{label} must be refused"));
        assert_eq!(refused.0, StatusCode::FORBIDDEN, "{label}");
    }
}

#[test]
fn the_start_response_tells_the_agent_what_to_do_next() {
    let watched = start_response(BackgroundTaskStart::Watched {
        task_id: "t1".into(),
        timeout_secs: 3600,
    });
    assert_eq!(watched["status"], "watched");
    let msg = watched["message"].as_str().unwrap();
    assert!(msg.contains("end your turn now"), "{msg}");
    assert!(msg.contains("lucidos background-task output t1"), "{msg}");

    let unwatched = start_response(BackgroundTaskStart::Unwatched {
        task_id: "t2".into(),
        timeout_secs: 3600,
    });
    assert_eq!(unwatched["status"], "unwatched");
    let msg = unwatched["message"].as_str().unwrap();
    assert!(msg.contains("do not end your turn"), "{msg}");
    assert!(msg.contains("lucidos background-task stop t2"), "{msg}");

    let polled = start_response(BackgroundTaskStart::Polled {
        task_id: "t4".into(),
        timeout_secs: 3600,
    });
    assert_eq!(polled["status"], "polled");
    let msg = polled["message"].as_str().unwrap();
    assert!(msg.contains("Keep your turn"), "{msg}");
    assert!(msg.contains("lucidos background-task wait t4"), "{msg}");
    assert!(
        msg.contains("If your turn ends first, the engine re-opens this thread"),
        "{msg}"
    );

    let finished = start_response(BackgroundTaskStart::Finished {
        task_id: "t3".into(),
        output: r#"{"exit_code":0,"stdout":"ok"}"#.into(),
    });
    assert_eq!(finished["status"], "finished");
    assert_eq!(
        finished["output"]["exit_code"], 0,
        "output is embedded as JSON, not as a string"
    );
}

#[test]
fn the_wait_response_adds_the_next_step_only_while_running() {
    let running = wait_response(
        "t5",
        serde_json::json!({"finished": false, "stdout": "a"}),
        &[],
        false,
    );
    let msg = running["message"].as_str().unwrap();
    assert!(msg.contains("lucidos background-task wait t5"), "{msg}");
    assert!(msg.contains("never batch"), "{msg}");
    assert!(running.get("child_reports").is_none());

    let duplicate = wait_response(
        "t5",
        serde_json::json!({"finished": false, "stdout": ""}),
        &[],
        true,
    );
    let dup_msg = duplicate["message"].as_str().unwrap();
    assert!(dup_msg.contains("Skipped waiting"), "{dup_msg}");
    assert!(
        dup_msg.contains("lucidos background-task wait t5"),
        "{dup_msg}"
    );

    let record = serde_json::json!({"finished": true, "exit_code": 0, "stdout": "b"});
    assert_eq!(wait_response("t5", record.clone(), &[], false), record);
    assert_eq!(wait_response("t5", record.clone(), &[], true), record);
}

#[test]
fn the_wait_response_carries_the_reports_it_took() {
    let report = ChildReport {
        card_id: Uuid::new_v4(),
        text: "[CHILD THREAD COMPLETED] review done".into(),
    };
    let running = wait_response(
        "t5",
        serde_json::json!({"finished": false, "stdout": "a"}),
        std::slice::from_ref(&report),
        false,
    );
    let msg = running["message"].as_str().unwrap();
    assert!(msg.contains("child_reports"), "{msg}");
    assert!(msg.contains("lucidos background-task wait t5"), "{msg}");
    assert_eq!(running["child_reports"][0]["report"], report.text);
    assert_eq!(
        running["child_reports"][0]["card_id"],
        report.card_id.to_string()
    );
    assert_eq!(running["stdout"], "a", "the task's output is untouched");

    let dup_with_report = wait_response(
        "t5",
        serde_json::json!({"finished": false, "stdout": ""}),
        std::slice::from_ref(&report),
        true,
    );
    let dup_msg = dup_with_report["message"].as_str().unwrap();
    assert!(dup_msg.contains("child_reports"), "{dup_msg}");
    assert!(dup_msg.contains("Skipped waiting"), "{dup_msg}");
    assert_eq!(dup_with_report["child_reports"][0]["report"], report.text);

    let finished = wait_response(
        "t5",
        serde_json::json!({"finished": true, "exit_code": 0}),
        std::slice::from_ref(&report),
        false,
    );
    assert!(!finished["message"].as_str().unwrap().contains("Re-issue"));
    assert_eq!(finished["child_reports"][0]["report"], report.text);
}
