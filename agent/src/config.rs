//! Files the agent keeps in its per-user directory: credentials, status and the control mailbox.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
};

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    pub hub: String,
    pub device_id: String,
    pub device_token: String,
}

pub fn dir() -> Result<PathBuf> {
    let d = match std::env::var_os("PULSE_AGENT_DIR") {
        Some(d) => PathBuf::from(d),
        None => {
            let home =
                std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).context("no home directory")?;
            PathBuf::from(home).join(".pulse-remote").join("agent")
        }
    };
    fs::create_dir_all(&d)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&d, fs::Permissions::from_mode(0o700))?;
    }
    Ok(d)
}

/// Created owner-only from the first byte. On Windows the user profile ACL already does this.
fn private_file() -> OpenOptions {
    let mut o = OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

fn write(name: &str, data: &[u8]) -> Result<()> {
    let d = dir()?;
    // Rename so a reader never sees a half-written file.
    let tmp = d.join(format!("{name}.tmp"));
    private_file().open(&tmp)?.write_all(data)?;
    fs::rename(tmp, d.join(name))?;
    Ok(())
}

pub fn save(c: &Config) -> Result<()> {
    write("config.json", &serde_json::to_vec_pretty(c)?)
}

pub fn load() -> Result<Config> {
    let data = fs::read(dir()?.join("config.json")).context("not paired yet: run `pulse-agent pair` first")?;
    Ok(serde_json::from_slice(&data)?)
}

/// Held for as long as an agent is running, so there is never more than one.
pub fn try_lock() -> Result<Option<File>> {
    let f = OpenOptions::new().write(true).create(true).truncate(false).open(dir()?.join("lock"))?;
    Ok(f.try_lock().is_ok().then_some(f))
}

pub fn is_running() -> Result<bool> {
    Ok(try_lock()?.is_none())
}

/// Exists while the kill switch is on.
pub fn lock_path() -> Result<PathBuf> {
    Ok(dir()?.join("locked"))
}

pub fn log_path() -> Result<PathBuf> {
    Ok(dir()?.join("audit.log"))
}

/// shortcut: never rotated; input is logged at most every 5s, rotate if it grows too large.
pub fn audit_log() -> Result<File> {
    let mut o = OpenOptions::new();
    o.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    Ok(o.open(log_path()?)?)
}

/// Deletes the credentials and state, keeping the audit log.
pub fn forget() -> Result<()> {
    for name in ["config.json", "status.json", "lock", "locked"] {
        match fs::remove_file(dir()?.join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

pub fn write_status(v: &serde_json::Value) {
    if let Err(e) = serde_json::to_vec_pretty(v).map_err(Into::into).and_then(|d| write("status.json", &d)) {
        crate::log!("could not write status file: {e}");
    }
}

pub fn read_status() -> Option<serde_json::Value> {
    serde_json::from_slice(&fs::read(dir().ok()?.join("status.json")).ok()?).ok()
}

/// Leave a request (`stop`, `disconnect`, `resume`) for the running agent.
pub fn send_command(cmd: &str) -> Result<()> {
    write(&format!("cmd-{cmd}"), b"")
}

pub fn take_command(cmd: &str) -> bool {
    dir().is_ok_and(|d| fs::remove_file(d.join(format!("cmd-{cmd}"))).is_ok())
}
