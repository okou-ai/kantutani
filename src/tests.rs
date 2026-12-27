use super::*;
use serde_json::json;
use store::{Phase, Session, Turn};

fn session(agent: Agent) -> Session {
    Session {
        name: "review".into(),
        launch: Launch {
            agent,
            cwd: "/test".into(),
            binary: "/test/bin".into(),
            model: None,
            env: vec![],
        },
        core_id: "core".into(),
        instance: Uuid::new_v4(),
        address: Some("t7".into()),
        native_id: Some("s1".into()),
        bound: true,
        conflict: false,
        turn: Some(Turn::new(Uuid::new_v4(), "hello", 3)),
    }
}
fn event(name: &str, turn: &str) -> Value {
    json!({"hook_event_name":name,"turn_id":turn,"prompt_id":turn,"session_id":"s1",
        "prompt":"hello","last_assistant_message":"answer"})
}
fn terminal(state: &str, turn: u64) -> Value {
    json!({"turn":turn,"status":{"state":state,"app":"codex"},"state":"live"})
}

#[test]
fn native_ids_and_osc_must_agree() {
    let mut s = session(Agent::Codex);
    hooks::apply(&mut s, &event("UserPromptSubmit", "current")).unwrap();
    hooks::apply(&mut s, &event("Stop", "previous")).unwrap();
    assert!(!turn::reconcile(&mut s, &terminal("done", 4)));
    hooks::apply(&mut s, &event("Stop", "current")).unwrap();
    for (state, seq) in [("done", 3), ("working", 3), ("blocked", 4)] {
        assert!(!turn::reconcile(&mut s, &terminal(state, seq)));
    }
    assert!(turn::reconcile(&mut s, &terminal("done", 5)));
    let t = s.turn.unwrap();
    assert_eq!(t.phase, Phase::Completed);
    assert_eq!(t.answer.as_deref(), Some("answer"));
}

#[test]
fn no_success_from_an_unrelated_or_missing_stop() {
    let mut s = session(Agent::Codex);
    hooks::apply(&mut s, &event("UserPromptSubmit", "request")).unwrap();
    let mut stop = event("Stop", "request");
    stop["agent_id"] = json!("nested");
    hooks::apply(&mut s, &stop).unwrap();
    stop["agent_id"] = Value::Null;
    stop["session_id"] = json!("another");
    hooks::apply(&mut s, &stop).unwrap();
    assert!(!turn::reconcile(&mut s, &terminal("idle", 4)));
    assert_eq!(s.turn.unwrap().phase, Phase::Running);
}

#[test]
fn claude_matches_prompt_id_and_drops_error_text() {
    let mut s = session(Agent::Claude);
    hooks::apply(&mut s, &event("UserPromptSubmit", "first")).unwrap();
    let mut stop = event("StopFailure", "first");
    stop["turn_id"] = json!("not-used");
    stop["error"] = json!("authentication_failed");
    hooks::apply(&mut s, &stop).unwrap();
    let t = s.turn.unwrap();
    assert_eq!(t.phase, Phase::Failed);
    assert!(t.answer.is_none());
}

#[test]
fn concurrent_manual_turn_cannot_steal_the_answer() {
    let mut s = session(Agent::Codex);
    hooks::apply(&mut s, &event("UserPromptSubmit", "first")).unwrap();
    hooks::apply(&mut s, &event("UserPromptSubmit", "other")).unwrap();
    hooks::apply(&mut s, &event("Stop", "first")).unwrap();
    assert!(!turn::reconcile(&mut s, &terminal("done", 4)));
    assert_eq!(s.turn.unwrap().phase, Phase::Uncertain);
}

#[test]
fn changed_native_session_freezes_writes() {
    let mut s = session(Agent::Claude);
    hooks::apply(
        &mut s,
        &json!({"hook_event_name":"SessionStart","session_id":"s2"}),
    )
    .unwrap();
    assert!(s.conflict);
    assert_eq!(s.native_id.as_deref(), Some("s1"));
    assert_eq!(s.turn.unwrap().phase, Phase::Uncertain);
}

#[test]
fn agy_requires_top_level_input_and_fully_idle_stop() {
    let mut s = session(Agent::Antigravity);
    let mut v = json!({"conversationId":"s1","rootConversationId":"s0","lastUserInput":"hello",
        "hookEventName":"PreInvocation","terminationReason":"NO_TOOL_CALL","fullyIdle":false});
    hooks::apply(&mut s, &v).unwrap();
    assert!(s.turn.as_ref().unwrap().native_turn.is_none());
    v["rootConversationId"] = json!("s1");
    hooks::apply(&mut s, &v).unwrap();
    v["hookEventName"] = json!("Stop");
    hooks::apply(&mut s, &v).unwrap();
    assert_eq!(s.turn.as_ref().unwrap().phase, Phase::Running);
    v["fullyIdle"] = json!(true);
    v["transcriptPath"] = json!("/test/transcript.jsonl");
    hooks::apply(&mut s, &v).unwrap();
    let t = s.turn.unwrap();
    assert_eq!(t.phase, Phase::Stopping);
    assert!(t.answer.is_none());
    assert_eq!(t.transcript.as_deref(), Some("/test/transcript.jsonl"));
}

#[test]
fn errors_override_provisional_answers() {
    let mut s = session(Agent::Codex);
    hooks::apply(&mut s, &event("UserPromptSubmit", "current")).unwrap();
    hooks::apply(&mut s, &event("Stop", "current")).unwrap();
    assert!(turn::reconcile(&mut s, &terminal("error", 4)));
    assert!(s.turn.as_ref().unwrap().answer.is_none());
    assert_eq!(s.turn.unwrap().phase, Phase::Failed);
}

#[test]
fn reject_paths_and_core_addresses() {
    for name in [
        "",
        ".",
        "..",
        "t1",
        "test/other",
        "-k",
        "name.with.dot",
        "r;echo",
    ] {
        assert!(!store::valid_name(name));
    }
    assert!(store::valid_name("test-1_a"));
}

#[test]
fn cli_schema() {
    use clap::CommandFactory;
    Cli::command().debug_assert();
}
