use crate::{
    agent::Agent,
    core::{Core, Rejected},
    session::terminal,
    store::{Phase, Session, Store, Turn, digest},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    thread::sleep,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub struct Outcome(pub Value, pub u8);
impl Outcome {
    fn result(t: &Turn) -> Self {
        let ok = t.phase == Phase::Completed;
        Self(
            json!({"request_id":t.request_id,"phase":t.phase,"native_turn":t.native_turn,
            "answer":if ok {t.answer.as_deref()} else {None},"reason":t.reason,"transcript":t.transcript}),
            if ok { 0 } else { 1 },
        )
    }
    fn pending(id: Uuid, status: &str, detail: Value) -> Self {
        Self(
            json!({"request_id":id,"phase":status,"detail":detail,"retry":"wait"}),
            2,
        )
    }
}

/// Core's counter includes permission questions. Require a correlated Stop
/// as well as a fresh terminal transition to an idle or done state.
pub fn reconcile(s: &mut Session, term: &Value) -> bool {
    let expected = s.agent().app();
    let Some(t) = s.pending() else {
        return false;
    };
    if t.phase == Phase::Uncertain {
        return false;
    }
    let state = &term["status"]["state"];
    let changed = term["turn"].as_u64().unwrap_or_default() > t.baseline;
    if term["state"] == "finished" {
        t.fail(
            Phase::Uncertain,
            "terminal exited before completion was confirmed",
        );
    } else if term["status"].is_object() && term["status"]["app"] != expected {
        t.fail(Phase::Uncertain, "OSC application changed");
    } else if state == "error" && (!t.from_error || changed) {
        // Claude keeps the previous error visible until it starts work. A
        // matching StopFailure can still fail the new request at any time.
        t.fail(Phase::Failed, "agent reported an error");
    } else if t.phase == Phase::Stopping && changed && (state == "idle" || state == "done") {
        t.phase = Phase::Completed;
    } else {
        return false;
    }
    true
}

/// agy can omit Stop on Esc. Only an explicit interrupt of this request can
/// substitute for the hook, and only for failure. Core counts blocked as a
/// turn boundary too, so compare with the working snapshot taken at cancel.
pub fn agy_interrupted(s: &mut Session, id: Uuid, before: &Value, after: &Value) -> bool {
    let Some(turn) = before["turn"].as_u64() else {
        return false;
    };
    if after["state"] != "live"
        || after["status"]["app"] != Agent::Antigravity.app()
        || after["status"]["state"] != "idle"
        || after["turn"].as_u64().is_none_or(|n| n <= turn)
    {
        return false;
    }
    let Some(t) = s
        .pending()
        .filter(|t| t.request_id == id && t.phase == Phase::Running)
    else {
        return false;
    };
    t.fail(Phase::Failed, "interrupted");
    true
}

fn pause(deadline: Instant) {
    sleep(Duration::from_millis(180).min(deadline.saturating_duration_since(Instant::now())));
}

pub fn wait(core: &mut Core, store: &Store, id: Uuid, deadline: Instant) -> Result<Outcome> {
    loop {
        {
            let mut snap = store.load()?;
            let t = snap.lookup(id)?.context("unknown request ID")?;
            if t.terminal() || t.phase == Phase::Uncertain {
                return Ok(Outcome::result(&t));
            }
            let term = terminal(core, &snap.data)?;
            if reconcile(&mut snap.data, &term) {
                snap.save()?;
                return Ok(Outcome::result(snap.data.turn.as_ref().unwrap()));
            }
            if term["status"]["state"] == "blocked" {
                return Ok(Outcome::pending(id, "blocked", term["status"].clone()));
            }
            if Instant::now() >= deadline {
                return Ok(Outcome::pending(id, "timeout", term["status"].clone()));
            }
        }
        pause(deadline);
    }
}

fn can_follow_claude_error(s: &Session) -> bool {
    // A failed send or a failure from a previous PTY says nothing about
    // whether this Claude prompt is ready for input.
    s.agent() == Agent::Claude
        && s.bound
        && s.turn.as_ref().is_some_and(|prev| {
            prev.phase == Phase::Failed
                && prev.address.is_some()
                && prev.address == s.address
                && prev.native_turn.is_some()
        })
}

pub(super) fn ready(s: &Session, t: &Value) -> Result<bool> {
    ensure!(!s.conflict, "vendor session changed. Inspect the terminal");
    ensure!(t["state"] == "live", "terminal has ended. Use resume");
    if t["status"].is_null() {
        return Ok(false);
    }
    ensure!(
        t["status"]["app"] == s.agent().app(),
        "unexpected OSC application"
    );
    match t["status"]["state"].as_str() {
        Some("idle" | "done") => Ok(s.bound || s.agent() != Agent::Claude),
        Some("error") if can_follow_claude_error(s) => Ok(true),
        Some("working") => Ok(false),
        Some("blocked") => bail!("blocked ({}). Use attach {}", t["status"]["kind"], s.name),
        _ => bail!("agent is not ready: {}", t["status"]),
    }
}

pub fn prompt(
    core: &mut Core,
    store: &Store,
    id: Uuid,
    text: &str,
    nowait: bool,
    deadline: Instant,
) -> Result<Outcome> {
    ensure!(
        !text.trim().is_empty()
            && text.len() <= 1024 * 1024
            && !text
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
        "invalid prompt text"
    );
    ensure!(
        !text.trim_start().starts_with('/'),
        "use attach for slash commands"
    );
    loop {
        ensure!(
            Instant::now() < deadline,
            "not submitted. Check status, native hook trust and pending requests"
        );
        {
            let mut snap = store.load()?;
            if let Some(t) = snap.lookup(id)? {
                ensure!(
                    t.fingerprint == digest(text),
                    "request ID reused with different text"
                );
                drop(snap);
                return wait(
                    core,
                    store,
                    id,
                    if nowait { Instant::now() } else { deadline },
                );
            }
            ensure!(
                !snap.data.launch.interactive,
                "interactive session. Use attach {}",
                snap.data.name
            );
            let term = terminal(core, &snap.data)?;
            if reconcile(&mut snap.data, &term) {
                snap.save()?;
            }
            if let Some(t) = snap.data.pending() {
                ensure!(
                    t.phase != Phase::Uncertain,
                    "previous request {} is uncertain. Inspect it before abandon",
                    t.request_id
                );
                ensure!(
                    term["status"]["state"] != "blocked",
                    "previous request {} is blocked. Use attach",
                    t.request_id
                );
            } else if ready(&snap.data, &term)? {
                // Serialize admission and reserve before crossing the RPC boundary.
                // Never hold state.lock across send: native hooks need it too.
                let _input = store.input()?;
                let addr = snap.data.address()?.to_owned();
                let turn = term["turn"].as_u64().context("missing terminal turn")?;
                snap.archive()?;
                let mut request = Turn::new(id, text, &addr, turn);
                request.from_error = term["status"]["state"] == "error";
                snap.data.turn = Some(request);
                snap.save()?;
                drop(snap);
                let mut params = json!({"terminal":addr,"text":text,"force":false,"wait":false});
                // Core 0.1.23 has no 'if done' or 'if error'. Keep the draft gate enabled.
                if term["status"]["state"] == "idle" {
                    params["if"] = json!("idle");
                }
                match core.request("terminal.send", params, deadline) {
                    Ok(reply) => {
                        if reply["turn"] != turn || reply["status"] != term["status"]["state"] {
                            let mut snap = store.load()?;
                            if let Some(t) = snap.data.turn.as_mut().filter(|t| t.request_id == id)
                            {
                                t.fail(Phase::Uncertain, "terminal changed during submission");
                                snap.save()?;
                            }
                        }
                    }
                    Err(e) => {
                        if let Some(Rejected(kind, _)) = e.downcast_ref::<Rejected>()
                            && matches!(kind.as_str(), "status_mismatch" | "blocked" | "not_found")
                        {
                            let mut snap = store.load()?;
                            if let Some(t) = snap
                                .data
                                .pending()
                                .filter(|t| t.request_id == id && t.phase == Phase::Sending)
                            {
                                t.fail(Phase::Failed, kind);
                                snap.save()?;
                            }
                        }
                        return Err(e.context(format!(
                            "inspect request {id} with wait before any new submission"
                        )));
                    }
                }
                break;
            }
        }
        pause(deadline);
    }
    if nowait {
        return Ok(Outcome(json!({"phase":"submitted","request_id":id}), 0));
    }
    wait(core, store, id, deadline)
}
