use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Mutex, time::Duration};

const PAIR_TTL_SECS: u64 = 600;

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Random hex secret. Every secret here has at least 128 bits, so a plain SHA-256 is enough at rest.
pub fn secret(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).expect("OS random generator unavailable");
    hex(&buf)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn hash(s: &str) -> String {
    hex(&Sha256::digest(s.as_bytes()))
}

fn data_dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("PULSE_HUB_DIR") {
        return Ok(d.into());
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).context("no home directory")?;
    Ok(PathBuf::from(home).join(".pulse-remote").join("hub"))
}

pub struct Db(Mutex<Connection>);

impl Db {
    pub fn open_default() -> Result<Self> {
        let dir = data_dir()?;
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Self::init(Connection::open(dir.join("hub.db"))?)
    }

    fn init(c: Connection) -> Result<Self> {
        // `token new` runs as a second process while the hub is up.
        c.busy_timeout(Duration::from_secs(5))?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS pair_tokens(hash TEXT PRIMARY KEY, expires INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS devices(id TEXT PRIMARY KEY, token_hash TEXT NOT NULL, hostname TEXT NOT NULL,
                 os TEXT NOT NULL, paired INTEGER NOT NULL, last_seen INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS logs(ts INTEGER NOT NULL, device_id TEXT NOT NULL, event TEXT NOT NULL);",
        )?;
        Ok(Db(Mutex::new(c)))
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn has_password(&self) -> Result<bool> {
        Ok(self.conn().query_row("SELECT 1 FROM settings WHERE key='password'", [], |_| Ok(())).optional()?.is_some())
    }

    pub fn reset_password(&self) -> Result<String> {
        let pw = secret(16);
        self.conn().execute("INSERT OR REPLACE INTO settings VALUES('password', ?1)", [hash(&pw)])?;
        Ok(pw)
    }

    pub fn check_password(&self, pw: &str) -> Result<bool> {
        let n: i64 = self.conn().query_row(
            "SELECT count(*) FROM settings WHERE key='password' AND value=?1",
            [hash(pw)],
            |r| r.get(0),
        )?;
        Ok(n == 1)
    }

    pub fn new_pair_token(&self) -> Result<String> {
        let token = secret(16);
        let c = self.conn();
        c.execute("DELETE FROM pair_tokens WHERE expires <= ?1", [now() as i64])?;
        c.execute("INSERT INTO pair_tokens VALUES(?1, ?2)", params![hash(&token), (now() + PAIR_TTL_SECS) as i64])?;
        Ok(token)
    }

    /// Consumes the pairing token and returns (device_id, device_token), or None if it is bad.
    pub fn pair(&self, token: &str, hostname: &str, os: &str) -> Result<Option<(String, String)>> {
        let c = self.conn();
        // A single DELETE makes consumption atomic, so a token can never pair two devices.
        if c.execute("DELETE FROM pair_tokens WHERE hash=?1 AND expires > ?2", params![hash(token), now() as i64])? != 1 {
            return Ok(None);
        }
        let (id, device_token) = (secret(8), secret(32));
        c.execute(
            "INSERT INTO devices VALUES(?1, ?2, ?3, ?4, ?5, ?5)",
            params![id, hash(&device_token), hostname, os, now() as i64],
        )?;
        Ok(Some((id, device_token)))
    }

    pub fn check_device(&self, id: &str, token: &str, hostname: &str, os: &str) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE devices SET hostname=?3, os=?4, last_seen=?5 WHERE id=?1 AND token_hash=?2",
            params![id, hash(token), hostname, os, now() as i64],
        )?;
        Ok(n == 1)
    }

    pub fn touch(&self, id: &str) -> Result<()> {
        self.conn().execute("UPDATE devices SET last_seen=?2 WHERE id=?1", params![id, now() as i64])?;
        Ok(())
    }

    /// (id, hostname, os, last_seen)
    pub fn devices(&self) -> Result<Vec<(String, String, String, i64)>> {
        let c = self.conn();
        let mut q = c.prepare("SELECT id, hostname, os, last_seen FROM devices ORDER BY hostname, id")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn remove_device(&self, id: &str) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM devices WHERE id=?1", [id])? == 1)
    }

    pub fn log(&self, device_id: &str, event: &str) {
        if let Err(e) = self.conn().execute("INSERT INTO logs VALUES(?1, ?2, ?3)", params![now() as i64, device_id, event]) {
            eprintln!("could not write connection log: {e}");
        }
    }

    /// (timestamp, device_id, event), newest first
    pub fn logs(&self) -> Result<Vec<(i64, String, String)>> {
        let c = self.conn();
        let mut q = c.prepare("SELECT ts, device_id, event FROM logs ORDER BY ts DESC, rowid DESC LIMIT 200")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_token_is_single_use_and_expires() {
        let db = Db::init(Connection::open_in_memory().unwrap()).unwrap();
        let t = db.new_pair_token().unwrap();
        let (id, dt) = db.pair(&t, "h", "os").unwrap().expect("first use pairs");
        assert!(db.pair(&t, "h", "os").unwrap().is_none(), "reuse rejected");
        assert!(db.check_device(&id, &dt, "h", "os").unwrap());
        assert!(!db.check_device(&id, "wrong", "h", "os").unwrap());

        let old = db.new_pair_token().unwrap();
        db.conn().execute("UPDATE pair_tokens SET expires = 0", []).unwrap();
        assert!(db.pair(&old, "h", "os").unwrap().is_none(), "expired rejected");
    }
}
