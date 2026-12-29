//! A shell in a pseudo-terminal, streamed to one viewer.

use crate::net::{binary, TERM};
use anyhow::Result;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

pub struct Term {
    master: Box<dyn MasterPty + Send>,
    /// Writes block when the shell is not reading, so they happen on their own thread.
    input: std::sync::mpsc::Sender<Vec<u8>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize { cols: cols.clamp(2, 1000), rows: rows.clamp(2, 1000), pixel_width: 0, pixel_height: 0 }
}

impl Term {
    pub fn spawn(session: u32, cols: u16, rows: u16, out: mpsc::Sender<Message>) -> Result<Term> {
        let pair = native_pty_system().openpty(size(cols, rows))?;
        let shell = if cfg!(windows) {
            "powershell.exe".to_string()
        } else {
            std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())
        };
        let mut cmd = CommandBuilder::new(shell);
        // A login shell gets the user's usual PATH, which a background service does not have.
        #[cfg(unix)]
        cmd.arg("-l");
        cmd.env("TERM", "xterm-256color");
        #[cfg(unix)]
        if std::env::var_os("LANG").is_none() {
            cmd.env("LANG", "en_US.UTF-8");
        }
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            cmd.cwd(home);
        }
        let mut child = pair.slave.spawn_command(cmd)?;
        // Keeping the slave open would stop the reader from ever seeing end of file.
        drop(pair.slave);
        let killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;

        let (input, input_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for data in input_rx {
                if writer.write_all(&data).and_then(|()| writer.flush()).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || out.blocking_send(binary(session, TERM, &buf[..n])).is_err() {
                    break;
                }
            }
            let msg = serde_json::json!({"type": "term_exit", "session": session});
            let _ = out.blocking_send(Message::text(msg.to_string()));
        });
        std::thread::spawn(move || {
            let _ = child.wait();
        });

        Ok(Term { master: pair.master, input, killer })
    }

    pub fn write(&self, data: &str) {
        let _ = self.input.send(data.as_bytes().to_vec());
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Err(e) = self.master.resize(size(cols, rows)) {
            crate::log!("terminal resize failed: {e}");
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.killer.kill();
    }
}
