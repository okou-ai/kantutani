use crate::store::Session;
use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{env, os::unix::fs::PermissionsExt, path::PathBuf};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    #[value(alias = "cdx")]
    Codex,
    #[value(aliases=["cc","claude-code"])]
    Claude,
    #[value(alias = "agy")]
    Antigravity,
}

impl Agent {
    pub fn command(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "agy",
        }
    }
    pub fn app(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude-code",
            Self::Antigravity => "antigravity",
        }
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Launch {
    pub agent: Agent,
    #[serde(default)]
    pub interactive: bool,
    pub cwd: PathBuf,
    pub binary: String,
    pub model: Option<String>,
    pub env: Vec<String>,
}

pub fn binary(program: &str) -> Result<String> {
    // Preserve symlink names (some CLIs select their mode by argv[0]).
    for dir in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        let p = std::path::absolute(dir.join(program))?;
        if p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            return p
                .into_os_string()
                .into_string()
                .map_err(|_| anyhow::anyhow!("non-UTF-8 path"));
        }
    }
    bail!("cannot find executable {program} on PATH")
}

fn hook_command() -> Result<String> {
    let exe = env::current_exe()?;
    let path = exe
        .to_str()
        .context("non-UTF-8 executable path")?
        .replace('\'', "'\\''");
    Ok(format!("'{path}' hook"))
}

pub fn agy_config() -> Result<Value> {
    let handler = json!([{"type":"command","command":hook_command()?,"timeout":5}]);
    Ok(json!({"kantutani":{"SessionStart":handler,"PreInvocation":handler,"Stop":handler}}))
}

fn add_hooks(agent: Agent, args: &mut Vec<String>) -> Result<()> {
    match agent {
        Agent::Codex => {
            let quoted = serde_json::to_string(&hook_command()?)?;
            for event in ["SessionStart", "UserPromptSubmit", "Stop", "Interrupt"] {
                let setting = format!(
                    r#"hooks.{event}=[{{hooks=[{{type="command",command={quoted},timeout=3}}]}}]"#
                );
                args.extend(["-c".into(), setting]);
            }
        }
        Agent::Claude => {
            let handler = hook_command()?;
            let mut hooks = json!({});
            for event in [
                "SessionStart",
                "UserPromptSubmit",
                "Stop",
                "StopFailure",
                "Interrupt",
            ] {
                hooks[event] =
                    json!([{"hooks":[{"type":"command","command":handler,"timeout":5}]}]);
            }
            args.extend(["--settings".into(), json!({"hooks":hooks}).to_string()]);
        }
        Agent::Antigravity => {} // Configured by the user via agy-hooks.
    }
    Ok(())
}

pub fn launch_params(s: &Session, resume: bool) -> Result<Value> {
    let l = &s.launch;
    let mut args = vec![l.binary.clone()];
    if let Some(model) = &l.model {
        ensure!(
            !model.is_empty() && !model.starts_with('-'),
            "invalid model"
        );
        args.extend(["--model".into(), model.clone()]);
    }
    let mut vars = json!({"PATH":env::var("PATH")?});
    let id = s.native_id.as_deref();
    if !l.interactive {
        if resume {
            ensure!(id.is_some(), "no vendor session ID recorded");
        }
        add_hooks(l.agent, &mut args)?;
        vars["KANTUTANI_HOME"] = json!(crate::store::home()?);
        vars["KANTUTANI_SESSION"] = json!(s.name);
        vars["KANTUTANI_INSTANCE"] = json!(s.instance);
    }
    match l.agent {
        Agent::Codex => {
            args.push("--no-daemon".into());
            if resume {
                args.push("resume".into());
                // With no ID, interactive Codex presents its native picker.
                args.extend(id.map(String::from));
            }
        }
        Agent::Claude => {
            args.push(if resume { "--resume" } else { "--session-id" }.into());
            args.push(id.context("missing Claude session ID")?.into());
        }
        Agent::Antigravity => {
            args.push("--no-server".into());
            if resume {
                if let Some(id) = id {
                    args.extend(["--conversation".into(), id.into()]);
                } else {
                    // Only interactive sessions can reach this path. Let the user choose.
                    args.extend(["--prompt-interactive".into(), "/resume".into()]);
                }
            }
        }
    }
    for key in &l.env {
        ensure!(
            !key.starts_with("HC_")
                && !key.starts_with("KANTUTANI_")
                && !key.is_empty()
                && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
            "invalid or reserved environment variable {key}"
        );
        vars[key] = Value::String(
            env::var(key).with_context(|| format!("missing environment variable {key}"))?,
        );
    }
    Ok(json!({"name":s.name,"cwd":l.cwd,"argv":args,"env":vars,
        "no_parent":true,"no_notify":true,"wait":false,"keep":false,
        "labels":{"kantutani":s.instance, "agent":l.agent}}))
}
