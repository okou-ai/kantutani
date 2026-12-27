//! JSON Lines over the supported hc transport. No socket discovery or PTY of our own.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, sync_channel},
    thread,
    time::{Duration, Instant},
};

pub fn hc() -> Command {
    Command::new(env::var_os("KANTATUNI_HC").unwrap_or_else(|| "hc".into()))
}

#[derive(Deserialize)]
struct Response {
    id: u64,
    error: Option<Value>,
    result: Option<Value>,
}

#[derive(Debug)]
pub struct Rejected(pub String, pub String);
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Core {}: {}", self.0, self.1)
    }
}
impl std::error::Error for Rejected {}

pub struct Core {
    pub id: String,
    process: Child,
    input: ChildStdin,
    replies: Receiver<Result<Response>>,
    seq: u64,
}

impl Drop for Core {
    fn drop(&mut self) {
        // Only the short-lived stdio bridge belongs to us.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Core {
    pub fn connect() -> Result<Self> {
        let mut process = hc()
            .arg("connect")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("cannot start hc connect. Install Herdr Core or set KANTATUNI_HC")?;
        let input = process.stdin.take().unwrap();
        let mut reader = BufReader::new(process.stdout.take().unwrap());
        let (tx, replies) = sync_channel(1);
        thread::spawn(move || {
            loop {
                let mut line = String::new();
                let result = (|| -> Result<Response> {
                    reader
                        .by_ref()
                        .take(32 * 1024 * 1024)
                        .read_line(&mut line)?;
                    ensure!(
                        line.ends_with('\n'),
                        "Core closed the connection or exceeded the reply limit"
                    );
                    Ok(serde_json::from_str(&line)?)
                })();
                let failed = result.is_err();
                if tx.send(result).is_err() || failed {
                    break;
                }
            }
        });
        let mut core = Self {
            process,
            input,
            replies,
            seq: 0,
            id: String::new(),
        };
        let hello = core.call("hello", json!({}))?;
        ensure!(
            hello["generation"] == 1,
            "unsupported Core protocol generation"
        );
        core.id = hello["core"]["id"]
            .as_str()
            .context("missing Core identity")?
            .to_owned();
        Ok(core)
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.request(method, params, Instant::now() + Duration::from_secs(15))
    }

    pub fn request(&mut self, method: &str, params: Value, deadline: Instant) -> Result<Value> {
        ensure!(
            Instant::now() < deadline,
            "deadline reached before {method}"
        );
        self.seq += 1;
        let msg = json!({"jsonrpc":"2.0", "method":method, "id":self.seq, "params":params});
        writeln!(self.input, "{msg}")?;
        let response = self
            .replies
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .with_context(|| format!("lost reply from {method}"))??;
        ensure!(response.id == self.seq, "unexpected Core RPC id");
        if let Some(err) = response.error {
            bail!(Rejected(
                err["data"]["kind"].as_str().unwrap_or("error").to_owned(),
                err["message"]
                    .as_str()
                    .unwrap_or("request rejected")
                    .to_owned()
            ));
        }
        response.result.context("missing Core result")
    }
}
