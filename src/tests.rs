use super::*;
use serde_json::json;
use store::{Phase, Session, Turn};

fn session(agent: Agent) -> Session {
    Session {
        name: "review".into(),
        launch: Launch {
            agent,
            interactive: false,
            cwd: "/test".into(),
            binary: "/test/bin".into(),
            model: None,
            env: vec![],
        },
        core_id: "core".into(),
        address: Some("t7".into()),
        native_id: Some("s1".into()),
        bound: true,
        conflict: false,
        turn: Some(Turn::new(Uuid::new_v4(), "hello", "t7", 3)),
    }
}
fn event(name: &str, turn: &str) -> Value {
    json!({"hook_event_name":name,"turn_id":turn,"prompt_id":turn,"session_id":"s1",
        "prompt":"hello","last_assistant_message":"answer"})
}
fn terminal(state: &str, turn: u64) -> Value {
    agent_terminal(Agent::Codex, state, turn)
}

fn agent_terminal(agent: Agent, state: &str, turn: u64) -> Value {
    json!({"turn":turn,"status":{"state":state,"app":agent.app()},"state":"live"})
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
fn only_a_bound_claude_failure_on_this_terminal_allows_error_recovery() {
    for agent in [Agent::Claude, Agent::Codex, Agent::Antigravity] {
        let mut s = session(agent);
        let error = agent_terminal(agent, "error", 4);
        let t = s.turn.as_mut().unwrap();
        t.fail(Phase::Failed, "not submitted");
        assert!(turn::ready(&s, &error).is_err());
        s.turn.as_mut().unwrap().native_turn = Some("first".into());
        assert_eq!(turn::ready(&s, &error).is_ok(), agent == Agent::Claude);
        assert!(turn::ready(&s, &agent_terminal(agent, "blocked", 4)).is_err());
        s.bound = false;
        assert!(turn::ready(&s, &error).is_err());
        s.bound = true;
        s.address = Some("t1b".into());
        assert!(turn::ready(&s, &error).is_err());
    }
}

#[test]
fn a_stale_error_does_not_fail_a_follow_up_even_after_reloading() {
    let mut s = session(Agent::Claude);
    s.turn.as_mut().unwrap().from_error = true;
    let mut s: Session = serde_json::from_value(serde_json::to_value(s).unwrap()).unwrap();
    let stale = agent_terminal(Agent::Claude, "error", 3);
    assert!(!turn::reconcile(&mut s, &stale));
    hooks::apply(&mut s, &event("UserPromptSubmit", "second")).unwrap();
    assert!(!turn::reconcile(&mut s, &stale));
    hooks::apply(&mut s, &event("Stop", "second")).unwrap();
    assert!(!turn::reconcile(&mut s, &stale));
    assert!(turn::reconcile(
        &mut s,
        &agent_terminal(Agent::Claude, "error", 4)
    ));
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
fn agy_interrupt_requires_the_same_request_and_a_new_idle_transition() {
    let mut s = session(Agent::Antigravity);
    let id = s.turn.as_ref().unwrap().request_id;
    let submit =
        json!({"conversationId":"s1","lastUserInput":"hello","hookEventName":"PreInvocation"});
    hooks::apply(&mut s, &submit).unwrap();
    // Turn 4 already advanced past the submission baseline (3) for a permission prompt.
    let before = agent_terminal(Agent::Antigravity, "working", 4);
    let idle = agent_terminal(Agent::Antigravity, "idle", 5);
    assert!(!turn::reconcile(&mut s, &idle));
    assert!(!turn::agy_interrupted(
        &mut s,
        Uuid::new_v4(),
        &before,
        &idle
    ));
    for after in [
        agent_terminal(Agent::Antigravity, "idle", 4),
        agent_terminal(Agent::Antigravity, "done", 5),
        terminal("idle", 5),
    ] {
        assert!(!turn::agy_interrupted(&mut s, id, &before, &after));
    }
    assert!(turn::agy_interrupted(&mut s, id, &before, &idle));
    hooks::apply(&mut s, &submit).unwrap();
    assert_eq!(s.turn.unwrap().phase, Phase::Failed);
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
        "t1b",
        "t9zz",
        "test/other",
        "-k",
        "name.with.dot",
        "r;echo",
    ] {
        assert!(!store::valid_name(name));
    }
    assert!(store::valid_name("test-1_a"));
    assert!(store::valid_name("t3po"));
    for address in ["t7", "t10", "t1b", "t9zz"] {
        assert!(store::local_address(address));
    }
    for other in ["t", "t0", "t1a", "t1l", "t1/b", "box/t1", "t1-2", "T1"] {
        assert!(!store::local_address(other));
    }
}

#[test]
fn cli_schema() {
    use clap::CommandFactory;
    Cli::command().debug_assert();
}

#[test]
fn interactive_launch_keeps_native_resume_arguments_without_hook_configuration() {
    for (agent, start, resume) in [
        (
            Agent::Codex,
            vec!["--no-daemon"],
            vec!["--no-daemon", "resume", "s1"],
        ),
        (
            Agent::Claude,
            vec!["--session-id", "s1"],
            vec!["--resume", "s1"],
        ),
        (
            Agent::Antigravity,
            vec!["--no-server"],
            vec!["--no-server", "--conversation", "s1"],
        ),
    ] {
        let mut s = session(agent);
        s.launch.interactive = true;
        for (resuming, expected) in [(false, start), (true, resume)] {
            let params = agent::launch_params(&s, resuming).unwrap();
            assert_eq!(params["argv"].as_array().unwrap()[1..], expected);
            assert_eq!(
                params["env"],
                json!({"PATH":std::env::var("PATH").unwrap()})
            );
            assert_eq!(params["keep"], false);
        }
    }
}

#[test]
fn antigravity_without_an_id_offers_history_only_to_interactive_users() {
    let mut s = session(Agent::Antigravity);
    s.native_id = None;
    assert!(agent::launch_params(&s, true).is_err());

    s.launch.interactive = true;
    let params = agent::launch_params(&s, true).unwrap();
    assert_eq!(
        params["argv"],
        json!([
            s.launch.binary,
            "--no-server",
            "--prompt-interactive",
            "/resume"
        ])
    );
}

#[test]
fn older_snapshots_still_require_an_exact_id_for_automation() {
    let mut saved = serde_json::to_value(session(Agent::Codex)).unwrap();
    saved["launch"]
        .as_object_mut()
        .unwrap()
        .remove("interactive");
    saved["native_id"] = Value::Null;
    let s: Session = serde_json::from_value(saved).unwrap();
    assert!(!s.launch.interactive);
    assert!(agent::launch_params(&s, true).is_err());
}
