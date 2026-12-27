//! Native hook callbacks never print anything to the model. A matching submit
//! binds one vendor turn to the persisted request. A screen is never an answer.
use crate::{
    agent::Agent,
    store::{Phase, Session, Store, digest},
};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    env,
    io::{self, Read},
};
use uuid::Uuid;

pub fn record() -> Result<()> {
    let (Ok(name), Ok(instance)) = (
        env::var("KANTATUNI_SESSION"),
        env::var("KANTATUNI_INSTANCE"),
    ) else {
        return Ok(());
    }; // an unrelated agy in a workspace with hooks installed
    let v: Value = serde_json::from_reader(io::stdin().take(16 * 1024 * 1024))?;
    let store = Store::open(&name, false)?;
    let mut snap = store.load()?;
    if snap.data.instance != Uuid::parse_str(&instance)? {
        return Ok(());
    }
    apply(&mut snap.data, &v)?;
    snap.save()
}

pub fn apply(s: &mut Session, v: &Value) -> Result<()> {
    let agent = s.agent();
    let agy = agent == Agent::Antigravity;
    let event = v[if agy {
        "hookEventName"
    } else {
        "hook_event_name"
    }]
    .as_str()
    .unwrap_or("");
    if v["agent_id"].is_string()
        || (agy
            && v["rootConversationId"].is_string()
            && v["rootConversationId"] != v["conversationId"])
    {
        return Ok(());
    }
    let Some(id) = v[if agy { "conversationId" } else { "session_id" }].as_str() else {
        return Ok(());
    };
    ensure!(
        !id.is_empty()
            && id.len() <= 200
            && !id.starts_with('-')
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
        "invalid session id"
    );
    if s.native_id.as_deref().is_some_and(|prev| prev != id) {
        if event == "SessionStart" {
            s.conflict = true;
            if let Some(t) = s.pending() {
                t.fail(Phase::Uncertain, "vendor session changed");
            }
        }
        return Ok(());
    }
    if event == "SessionStart" || (agy && matches!(event, "PreInvocation" | "Stop")) {
        s.native_id = Some(id.into());
        s.bound = true;
    }
    if !s.bound || s.conflict {
        return Ok(());
    }
    let Some(t) = s.pending() else {
        return Ok(());
    };
    if t.phase == Phase::Uncertain {
        return Ok(());
    }
    let turn = match agent {
        Agent::Codex => v["turn_id"].as_str(),
        Agent::Claude => v["prompt_id"].as_str(),
        Agent::Antigravity => Some(id),
    }
    .filter(|id| !id.is_empty());
    let Some(turn) = turn else {
        return Ok(());
    };
    if matches!(event, "UserPromptSubmit" | "PreInvocation") {
        let text = v[if agy { "lastUserInput" } else { "prompt" }].as_str();
        if text.map(digest).as_ref() != Some(&t.fingerprint)
            || t.native_turn.as_deref().is_some_and(|other| other != turn)
        {
            t.fail(Phase::Uncertain, "another prompt was submitted");
        } else {
            t.native_turn = Some(turn.into());
            t.phase = Phase::Running;
            t.answer = None;
        }
        return Ok(());
    }
    if t.native_turn.as_deref() != Some(turn) {
        return Ok(());
    }
    match event {
        "Interrupt" => t.fail(Phase::Failed, "interrupted"),
        "StopFailure" => t.fail(Phase::Failed, v["error"].as_str().unwrap_or("vendor error")),
        "Stop" if agy => {
            if v["lastUserInput"].as_str().map(digest).as_ref() != Some(&t.fingerprint) {
                t.fail(Phase::Uncertain, "different Antigravity input");
            } else if v["terminationReason"] != "NO_TOOL_CALL" {
                t.fail(
                    Phase::Failed,
                    v["terminationReason"]
                        .as_str()
                        .unwrap_or("unknown termination"),
                );
            } else if v["fullyIdle"] == true {
                // A hook-supplied path is a hint only. Never open files based on PTY input.
                t.transcript = v["transcriptPath"].as_str().map(str::to_owned);
                t.phase = Phase::Stopping;
            }
        }
        "Stop" => {
            t.phase = Phase::Stopping;
            t.answer = v["last_assistant_message"].as_str().map(str::to_owned);
        }
        _ => {}
    }
    Ok(())
}
