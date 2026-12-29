//! A shell in a pseudo-terminal, streamed to one viewer.

use crate::net::{binary, TERM};
use anyhow::Result;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
#[cfg(unix)]
use sysinfo::Signal;
use sysinfo::{Pid, ProcessStatus, ProcessesToUpdate, System};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// Kills the shell and every process in its session or descended from it, including background jobs.
/// Something that deliberately detaches into its own session and is re-parented still escapes.
fn kill_tree(shell: u32) {
    let Ok(mut system) = System::new() else { return };
    let shell = Pid::from_u32(shell);
    system.refresh_processes(ProcessesToUpdate::All, true);
    // Frozen first, so it cannot start anything new while its children are swept.
    #[cfg(unix)]
    if let Some(p) = system.process(shell) {
        p.kill_with(Signal::Stop);
    }
    // Repeated because a child can fork between the scan and its own death. Bounded so a
    // process that cannot be killed does not hang the kill switch.
    for _ in 0..5 {
        let processes = system.processes();
        let mut found = false;
        for (pid, process) in processes {
            #[cfg(unix)]
            let same_session = process.session_id() == Some(shell);
            #[cfg(not(unix))]
            let same_session = false;
            // Bounded walk, in case recycled process ids make a loop.
            let child = std::iter::successors(process.parent(), |p| processes.get(p)?.parent()).take(64).any(|p| p == shell);
            let dead = matches!(process.status(), ProcessStatus::Zombie | ProcessStatus::Dead);
            if *pid != shell && !dead && (same_session || child) {
                process.kill();
                found = true;
            }
        }
        if !found {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        system.refresh_processes(ProcessesToUpdate::All, true);
    }
    // SIGKILL: the PTY library's own kill only sends SIGHUP, which a shell can ignore.
    if let Some(p) = system.process(shell) {
        p.kill();
    }
}

pub struct Term {
    master: Box<dyn MasterPty + Send>,
    /// Writes block when the shell is not reading, so they happen on their own thread.
    input: std::sync::mpsc::Sender<Vec<u8>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    pid: Option<u32>,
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
        let pid = child.process_id();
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

        Ok(Term { master: pair.master, input, killer, pid })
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
        if let Some(pid) = self.pid {
            kill_tree(pid);
        }
        let _ = self.killer.kill();
    }
}
