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
    Ok(json!({"kantatuni":{"SessionStart":handler,"PreInvocation":handler,"Stop":handler}}))
}

pub fn launch_params(s: &Session, resume: bool) -> Result<Value> {
    let l = &s.launch;
    let mut args = vec![l.binary.clone()];
    let handler = hook_command()?;
    if let Some(model) = &l.model {
        ensure!(
            !model.is_empty() && !model.starts_with('-'),
            "invalid model"
        );
        args.extend(["--model".into(), model.clone()]);
    }
    let id = s.native_id.as_deref();
    if resume {
        ensure!(id.is_some(), "no vendor session ID recorded");
    }
    match l.agent {
        Agent::Codex => {
            // Keep the hooks in the same process environment as this PTY.
            args.push("--no-daemon".into());
            for event in ["SessionStart", "UserPromptSubmit", "Stop", "Interrupt"] {
                let quoted = serde_json::to_string(&handler)?;
                let setting = format!(
                    r#"hooks.{event}=[{{hooks=[{{type="command",command={quoted},timeout=3}}]}}]"#
                );
                args.extend(["-c".into(), setting]);
            }
            if resume {
                args.extend(["resume".into(), id.unwrap().into()]);
            }
        }
        Agent::Claude => {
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
            args.push(if resume { "--resume" } else { "--session-id" }.into());
            args.push(id.context("missing Claude session ID")?.into());
        }
        Agent::Antigravity => {
            args.push("--no-server".into());
            if resume {
                args.extend(["--conversation".into(), id.unwrap().into()]);
            }
        }
    }
    let mut vars = json!({
        "KANTATUNI_HOME":crate::store::home()?,
        "KANTATUNI_SESSION":s.name, "KANTATUNI_INSTANCE":s.instance,
        "PATH":env::var("PATH")?,
    });
    for key in &l.env {
        ensure!(
            !key.starts_with("HC_")
                && !key.starts_with("KANTATUNI_")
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
        "labels":{"kantatuni":s.instance, "agent":l.agent}}))
}
