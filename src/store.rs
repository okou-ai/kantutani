//! One replace-on-write snapshot per session. Archive the last result before
//! admitting another prompt so a late waiter always has an addressable result.
use crate::agent::{Agent, Launch};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{DirBuilder, File, OpenOptions},
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

pub fn digest(text: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(text.trim().replace("\r\n", "\n").as_bytes())
    )
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Sending,
    Running,
    Stopping,
    Completed,
    Failed,
    Uncertain,
    Abandoned,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Turn {
    pub request_id: Uuid,
    pub fingerprint: String,
    pub address: Option<String>,
    pub baseline: u64,
    #[serde(default)]
    pub from_error: bool,
    pub phase: Phase,
    pub native_turn: Option<String>,
    pub answer: Option<String>,
    pub reason: Option<String>,
    pub transcript: Option<String>,
}

impl Turn {
    pub fn new(request_id: Uuid, text: &str, address: &str, baseline: u64) -> Self {
        Self {
            request_id,
            fingerprint: digest(text),
            address: Some(address.to_owned()),
            baseline,
            from_error: false,
            phase: Phase::Sending,
            native_turn: None,
            answer: None,
            reason: None,
            transcript: None,
        }
    }

    pub fn terminal(&self) -> bool {
        matches!(
            self.phase,
            Phase::Completed | Phase::Failed | Phase::Abandoned
        )
    }

    pub fn fail(&mut self, phase: Phase, reason: impl Into<String>) {
        self.phase = phase;
        self.answer = None;
        self.reason = Some(reason.into());
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Session {
    pub name: String,
    pub launch: Launch,
    pub core_id: String,
    pub address: Option<String>,
    pub native_id: Option<String>,
    pub bound: bool,
    pub conflict: bool,
    pub turn: Option<Turn>,
}
impl Session {
    pub fn agent(&self) -> Agent {
        self.launch.agent
    }
    pub fn address(&self) -> Result<&str> {
        self.address
            .as_deref()
            .context("terminal not bound. Check hc ls, then run recover")
    }
    pub fn pending(&mut self) -> Option<&mut Turn> {
        self.turn.as_mut().filter(|t| !t.terminal())
    }
}

pub struct Store(pub PathBuf);
pub struct Snapshot<'a> {
    store: &'a Store,
    _guard: File,
    pub data: Session,
}
impl Snapshot<'_> {
    pub fn save(&self) -> Result<()> {
        self.store.write("session.json", &self.data)
    }
    pub fn archive(&self) -> Result<()> {
        if let Some(t) = &self.data.turn {
            ensure!(t.terminal(), "previous request unresolved");
            self.store.write(&format!("{}.json", t.request_id), t)?;
        }
        Ok(())
    }
    pub fn lookup(&self, id: Uuid) -> Result<Option<Turn>> {
        if let Some(t) = &self.data.turn
            && t.request_id == id
        {
            return Ok(Some(t.clone()));
        }
        match File::open(self.store.0.join(format!("{id}.json"))) {
            Ok(file) => Ok(Some(serde_json::from_reader(file)?)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

pub fn home() -> Result<PathBuf> {
    let dir = if let Some(home) = env::var_os("KANTUTANI_HOME") {
        PathBuf::from(home)
    } else {
        let base = match env::var_os("XDG_STATE_HOME") {
            Some(path) => PathBuf::from(path),
            None => {
                PathBuf::from(env::var_os("HOME").context("HOME is missing")?).join(".local/state")
            }
        };
        base.join("kantutani")
    };
    ensure!(dir.is_absolute(), "use an absolute state directory");
    private_dir(&dir)?;
    Ok(dir)
}

fn private_dir(path: &Path) -> Result<()> {
    DirBuilder::new().mode(0o700).recursive(true).create(path)?;
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.permissions().mode() & 0o077 == 0,
        "{} must be a private directory (0700)",
        path.display()
    );
    Ok(())
}

// Core 0.1.23 uses a nonzero first digit, then a 30-symbol alphabet.
pub fn local_address(value: &str) -> bool {
    let Some(id) = value.strip_prefix('t') else {
        return false;
    };
    id.starts_with(|c: char| matches!(c, '1'..='9'))
        && id
            .bytes()
            .all(|c| b"0123456789bcdfghjkmnpqrstvwxyz".contains(&c))
}

pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
        && !local_address(name)
}

impl Store {
    pub fn open(name: &str, create: bool) -> Result<Self> {
        ensure!(
            valid_name(name),
            "invalid name. Use a-z followed by up to 31 lowercase letters, digits, - or _. Core addresses like t7 are reserved"
        );
        let path = home()?.join(name);
        ensure!(create || path.is_dir(), "unknown session {name}");
        private_dir(&path)?;
        Ok(Self(path))
    }
    fn write(&self, name: &str, data: &impl Serialize) -> Result<()> {
        let mut tmp = NamedTempFile::new_in(&self.0)?;
        serde_json::to_writer(&mut tmp, data)?;
        tmp.as_file().sync_all()?;
        tmp.persist(self.0.join(name))?;
        File::open(&self.0)?.sync_all()?;
        Ok(())
    }
    pub fn lock(&self, name: &str) -> Result<File> {
        Ok(OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(self.0.join(name))?)
    }
    pub fn init(&self, session: &Session) -> Result<()> {
        let f = self.lock("state.lock")?;
        f.lock()?;
        ensure!(
            !self.0.join("session.json").try_exists()?,
            "session already exists. Use status or resume"
        );
        self.write("session.json", session)
    }
    pub fn load(&self) -> Result<Snapshot<'_>> {
        let f = self.lock("state.lock")?;
        f.lock()?;
        let data = serde_json::from_reader(
            File::open(self.0.join("session.json")).context("missing session record")?,
        )?;
        Ok(Snapshot {
            store: self,
            _guard: f,
            data,
        })
    }
    /// Both a managed writer and a send need this lease. Observers never do.
    pub fn input(&self) -> Result<File> {
        let guard = self.lock("input.lock")?;
        guard
            .try_lock()
            .context("input busy. Detach the interactive writer or wait for the send")?;
        Ok(guard)
    }
}
