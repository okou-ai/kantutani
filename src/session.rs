use crate::{
    agent::{Agent, Launch, launch_params},
    core::{Core, Rejected, hc},
    store::{self, Phase, Session, Snapshot, Store},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{fs, process::Command};
use uuid::Uuid;

pub fn owned(s: &Session, t: &Value) -> Result<()> {
    let label = &t["labels"]["kantutani"];
    // Older launches use a UUID label. They may lack an address when the
    // old client rejected Core addresses such as t1b before saving them.
    let bound = s.address.as_ref().is_some_and(|a| t["address"] == *a);
    let legacy = label.as_str().is_some_and(|v| Uuid::parse_str(v).is_ok());
    ensure!(
        (label == s.name.as_str() || legacy)
            && (s.address.is_none() || bound)
            && t["name"] == s.name
            && t["argv"][0] == s.launch.binary
            && t["keep"] == false,
        "terminal identity mismatch. Refusing to control another session"
    );
    Ok(())
}

fn check_core(core: &Core, s: &Session) -> Result<()> {
    ensure!(
        s.core_id == core.id,
        "Core identity changed. Check HC_SESSION and HC_SOCKET"
    );
    Ok(())
}

pub fn terminal(core: &mut Core, s: &Session) -> Result<Value> {
    check_core(core, s)?;
    let t = core.call("terminal.get", json!({"terminal":s.address()?}))?;
    owned(s, &t)?;
    Ok(t)
}

pub fn summary(s: &Session, t: &Value) -> Value {
    json!({"name":s.name,"agent":s.agent(),"cwd":s.launch.cwd,"address":s.address,
        "native_id":s.native_id,"interactive":s.launch.interactive,"hook_ready":s.bound,"conflict":s.conflict,
        "state":t["state"],"status":t["status"],"request":s.turn.as_ref().map(|r|
           json!({"request_id":r.request_id,"phase":r.phase,"reason":r.reason}))})
}

pub fn list(core: &mut Core) -> Result<Value> {
    let mut rows = vec![];
    let ts = core.call("terminal.list", json!({"all":true}))?;
    let terminals = ts["terminals"].as_array().context("invalid list")?;
    for item in fs::read_dir(store::home()?)? {
        let entry = item?;
        if !entry.file_type()?.is_dir() || !entry.path().join("session.json").is_file() {
            continue;
        }
        let store = Store::open(&entry.file_name().to_string_lossy(), false)?;
        let snap = store.load()?;
        let s = &snap.data;
        let t = terminals
            .iter()
            .find(|t| s.core_id == core.id && s.address.is_some() && owned(s, t).is_ok())
            .unwrap_or(&Value::Null);
        rows.push(summary(s, t));
    }
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!(rows))
}

fn bind(mut snap: Snapshot<'_>, t: Value) -> Result<Value> {
    owned(&snap.data, &t)?;
    let address = t["address"].as_str().context("missing address")?;
    ensure!(store::local_address(address), "expected a local address");
    snap.data.address = Some(address.to_owned());
    snap.save()?;
    Ok(summary(&snap.data, &t))
}

// Hold state.lock until the address is saved. A fast SessionStart hook
// must see its HC_TERMINAL_ID bound even if it runs before the RPC returns.
fn run(core: &mut Core, snap: Snapshot<'_>, params: Value) -> Result<Value> {
    let t = core.call("terminal.run", params).context(
        "launch did not return a terminal. Check hc ls and use recover before starting again",
    )?;
    bind(snap, t)
}

pub fn start(core: &mut Core, name: String, launch: Launch, resume: Option<Uuid>) -> Result<Value> {
    let store = Store::open(&name, true)?;
    let _input = store.input()?;
    let native_id = resume.or_else(|| (launch.agent == Agent::Claude).then(Uuid::new_v4));
    let s = Session {
        name,
        launch,
        native_id: native_id.map(|x| x.to_string()),
        core_id: core.id.clone(),
        bound: false,
        conflict: false,
        address: None,
        turn: None,
    };
    let params = launch_params(&s, resume.is_some())?;
    store.init(&s)?;
    run(core, store.load()?, params)
}

pub fn recover(core: &mut Core, store: &Store) -> Result<Value> {
    let _input = store.input()?;
    let snap = store.load()?;
    let s = &snap.data;
    check_core(core, s)?;
    let target = s.address.as_ref().unwrap_or(&s.name);
    let t = core.call("terminal.get", json!({"terminal":target}))?;
    // A name alone can also resolve to the last finished terminal.
    ensure!(
        s.address.is_some() || t["state"] == "live",
        "no live terminal to recover"
    );
    bind(snap, t)
}

pub fn resume(core: &mut Core, store: &Store, interactive: bool) -> Result<Value> {
    let _input = store.input()?;
    let mut snap = store.load()?;
    let s = &mut snap.data;
    check_core(core, s)?;
    ensure!(
        s.pending().is_none(),
        "resolve the pending request with wait or abandon first"
    );
    if s.address.is_some() {
        match terminal(core, s) {
            Ok(t) => ensure!(t["state"] == "finished", "already live. Use attach"),
            Err(e)
                if e.downcast_ref::<Rejected>()
                    .is_some_and(|r| r.0 == "not_found") => {}
            Err(e) => return Err(e),
        }
    } else {
        // A lost launch reply may have left a live terminal with this name.
        let rows = core.call("terminal.list", json!({}))?;
        ensure!(
            !rows["terminals"]
                .as_array()
                .context("invalid list")?
                .iter()
                .any(|t| t["name"] == s.name),
            "check the live terminal with recover"
        );
    }
    s.launch.interactive |= interactive;
    s.address = None;
    s.bound = false;
    s.conflict = false;
    let params = launch_params(s, true)?;
    snap.save()?;
    run(core, snap, params)
}

pub enum Action {
    Status,
    Read(u32),
    Cancel,
    Stop,
    Attach(bool, u32),
}
pub fn action(core: &mut Core, store: &Store, op: Action) -> Result<Option<Value>> {
    let _input = match op {
        Action::Attach(false, _) | Action::Stop | Action::Cancel => Some(store.input()?),
        _ => None,
    };
    let mut snap = store.load()?;
    let t = terminal(core, &snap.data)?;
    let address = snap.data.address()?.to_owned();
    if matches!(op, Action::Status) {
        if crate::turn::reconcile(&mut snap.data, &t) {
            snap.save()?;
        }
        return Ok(Some(summary(&snap.data, &t)));
    }
    if let Action::Read(lines) = op {
        return core
            .call("terminal.read", json!({"terminal":address,"lines":lines}))
            .map(Some);
    }
    ensure!(t["state"] == "live", "terminal has ended. Use resume");
    let result = match op {
        Action::Attach(observe, history) => {
            drop(snap);
            let mut cmd: Command = hc();
            cmd.arg("attach")
                .arg(&address)
                .arg("--history")
                .arg(history.to_string());
            if observe {
                cmd.arg("--observe");
            }
            // Keep the write lease in this process for the lifetime of the viewer.
            ensure!(cmd.status()?.success(), "viewer disconnected with an error");
            return Ok(None);
        }
        Action::Cancel => {
            ensure!(t["status"]["state"] == "working", "agent is not working");
            let request = snap.data.pending().map(|r| r.request_id);
            let agy = snap.data.agent() == Agent::Antigravity
                && t["status"]["app"] == Agent::Antigravity.app();
            // Keep the input lease but let hooks and waiters update the request.
            drop(snap);
            let out = core.call(
                "terminal.interrupt",
                json!({"terminal":address,"timeout":3.0}),
            )?;
            if agy
                && out["outcome"] == "stopped"
                && let Some(id) = request
            {
                let mut snap = store.load()?;
                let after = terminal(core, &snap.data)?;
                if crate::turn::agy_interrupted(&mut snap.data, id, &t, &after) {
                    snap.save()?;
                }
            }
            out
        }
        Action::Stop => {
            drop(snap);
            let out = core.call("terminal.kill", json!({"terminal":address}))?;
            let mut snap = store.load()?;
            if let Some(r) = snap.data.pending() {
                r.fail(Phase::Failed, "terminal stopped by user");
                snap.save()?;
            }
            json!({"address":address,"state":out["state"]})
        }
        _ => unreachable!(),
    };
    Ok(Some(result))
}

pub fn abandon(store: &Store, id: Uuid) -> Result<Value> {
    let _input = store.input()?;
    let mut snap = store.load()?;
    let Some(t) = snap.data.pending().filter(|r| r.request_id == id) else {
        bail!("no pending request with that ID");
    };
    t.fail(
        Phase::Abandoned,
        "explicitly abandoned. The agent may still be running",
    );
    snap.save()?;
    Ok(json!({"request_id":id,"phase":"abandoned"}))
}
