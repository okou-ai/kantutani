mod agent;
mod core;
mod hooks;
mod session;
mod store;
mod turn;

use agent::{Agent, Launch};
use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use core::Core;
use serde_json::{Value, json};
use session::Action;
use std::{
    io::{self, Read},
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};
use store::Store;
use turn::Outcome;
use uuid::Uuid;

#[derive(Parser)]
#[command(version, about, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}
#[derive(Args)]
struct Start {
    agent: Agent,
    /// Use the native TUI without kantutani hooks or managed prompts.
    #[arg(long)]
    interactive: bool,
    #[arg(long, short)]
    name: String,
    #[arg(long, default_value = ".")]
    cwd: PathBuf,
    #[arg(long)]
    model: Option<String>,
    /// Pass a named variable to the terminal. Only its name is stored.
    #[arg(long = "env", value_name = "NAME")]
    env: Vec<String>,
    /// Executable path, never a shell command.
    #[arg(long)]
    bin: Option<String>,
    /// Import a specific vendor session.
    #[arg(long)]
    resume: Option<Uuid>,
}
#[derive(Args)]
struct Limits {
    /// Seconds for admission and completion. Timeouts do not cancel work.
    #[arg(long,default_value_t=180,value_parser=clap::value_parser!(u64).range(1..=86400))]
    timeout: u64,
}
impl Limits {
    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_secs(self.timeout)
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Show locally installed agent executables.
    Agents,
    /// Launch a named native TUI in Core.
    Start(Start),
    /// Inspect managed sessions.
    #[command(alias = "ls")]
    List,
    /// Inspect terminal state and the last request.
    Status { name: String },
    /// Send plain text to one agent. Pass - to read stdin.
    Prompt {
        name: String,
        text: String,
        /// Stable UUID for joining a previous request without resubmitting.
        #[arg(long)]
        request_id: Option<Uuid>,
        #[arg(long)]
        no_wait: bool,
        #[command(flatten)]
        limits: Limits,
    },
    /// Collect the current request or a specific saved request.
    Wait {
        name: String,
        #[arg(long)]
        request_id: Option<Uuid>,
        #[command(flatten)]
        limits: Limits,
    },
    /// Enter the native terminal. Ctrl+\ detaches.
    Attach {
        name: String,
        #[arg(long)]
        observe: bool,
        #[arg(long, default_value_t = 0)]
        history: u32,
    },
    /// Read the visible screen or include scrollback.
    Read {
        name: String,
        #[arg(long, default_value_t = 0)]
        lines: u32,
    },
    /// Interrupt work using the native terminal shortcut.
    Cancel { name: String },
    /// Terminate the managed PTY. The local session record remains.
    Stop { name: String },
    /// Reopen a finished session. Interactive Codex and Antigravity can show their history pickers.
    Resume {
        name: String,
        /// Switch this session to interactive mode on relaunch.
        #[arg(long)]
        interactive: bool,
    },
    /// Recover the PTY binding after a lost start reply, without relaunching.
    Recover { name: String },
    /// Release an unresolved request after manual inspection. Never sends input.
    Abandon { name: String, request_id: Uuid },
    /// Print a mergeable Antigravity hooks.json entry.
    AgyHooks,
    #[command(hide = true)]
    Hook,
}

fn run(cmd: Cmd) -> Result<Outcome> {
    let ok = |v: Value| Outcome(v, 0);
    let mut core = match cmd {
        Cmd::Agents => {
            return Ok(ok(json!(
                Agent::value_variants()
                    .iter()
                    .map(|a| json!({"agent":a,"executable":agent::binary(a.command()).ok()}))
                    .collect::<Vec<_>>()
            )));
        }
        Cmd::AgyHooks => return Ok(ok(agent::agy_config()?)),
        Cmd::Hook => {
            hooks::record()?;
            return Ok(ok(Value::Null));
        }
        Cmd::Abandon { name, request_id } => {
            return Ok(ok(session::abandon(
                &Store::open(&name, false)?,
                request_id,
            )?));
        }
        _ => Core::connect()?,
    };
    let (name, op) = match cmd {
        Cmd::Start(s) => {
            let cwd = s.cwd.canonicalize().context("working directory")?;
            ensure!(cwd.is_dir(), "expected a directory");
            let binary = agent::binary(s.bin.as_deref().unwrap_or(s.agent.command()))?;
            let launch = Launch {
                agent: s.agent,
                interactive: s.interactive,
                cwd,
                binary,
                model: s.model,
                env: s.env,
            };
            return Ok(ok(session::start(&mut core, s.name, launch, s.resume)?));
        }
        Cmd::List => return Ok(ok(session::list(&mut core)?)),
        Cmd::Status { name } => (name, Action::Status),
        Cmd::Attach {
            name,
            observe,
            history,
        } => (name, Action::Attach(observe, history)),
        Cmd::Read { name, lines } => (name, Action::Read(lines)),
        Cmd::Cancel { name } => (name, Action::Cancel),
        Cmd::Stop { name } => (name, Action::Stop),
        Cmd::Resume { name, interactive } => {
            return Ok(ok(session::resume(
                &mut core,
                &Store::open(&name, false)?,
                interactive,
            )?));
        }
        Cmd::Recover { name } => {
            return Ok(ok(session::recover(
                &mut core,
                &Store::open(&name, false)?,
            )?));
        }
        Cmd::Prompt {
            name,
            mut text,
            request_id,
            no_wait,
            limits,
        } => {
            if text == "-" {
                text.clear();
                io::stdin()
                    .take(1024 * 1024 + 1)
                    .read_to_string(&mut text)?;
            }
            let id = request_id.unwrap_or_else(Uuid::new_v4);
            return turn::prompt(
                &mut core,
                &Store::open(&name, false)?,
                id,
                &text.replace("\r\n", "\n"),
                no_wait,
                limits.deadline(),
            )
            .with_context(|| format!("request {id}"));
        }
        Cmd::Wait {
            name,
            request_id,
            limits,
        } => {
            let store = Store::open(&name, false)?;
            let id = match request_id {
                Some(id) => id,
                None => {
                    store
                        .load()?
                        .data
                        .turn
                        .as_ref()
                        .context("no prompt yet")?
                        .request_id
                }
            };
            return turn::wait(&mut core, &store, id, limits.deadline());
        }
        _ => unreachable!(),
    };
    Ok(ok(session::action(
        &mut core,
        &Store::open(&name, false)?,
        op,
    )?
    .unwrap_or_default()))
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(Outcome(data, code)) => {
            if !data.is_null() {
                println!("{data}");
            }
            ExitCode::from(code)
        }
        Err(err) => {
            eprintln!("{}", json!({"error":format!("{err:#}")}));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
