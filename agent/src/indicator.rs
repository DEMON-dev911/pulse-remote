//! "Someone is connected" indicator with a Disconnect button, drawn by a tool the OS already has:
//! a menu bar item on macOS, a tray icon on Windows, a small banner on Linux.

use crate::net::Command;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Stdio},
};
use tokio::sync::mpsc::UnboundedSender;

fn command(label: &str) -> std::process::Command {
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("osascript");
        c.args(["-l", "JavaScript", "-e", include_str!("indicator.js"), label]);
        c
    }
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("powershell.exe");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", include_str!("indicator.ps1")]);
        c.env("PULSE_LABEL", label);
        // CREATE_NO_WINDOW: the agent may have no console of its own to share.
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        c
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut c = std::process::Command::new("zenity");
        c.args(["--info", "--title=Pulse Remote", "--ok-label=Hide", "--extra-button=Disconnect"]);
        c.arg(format!("--text={label}"));
        c
    }
}

pub struct Indicator {
    commands: UnboundedSender<Command>,
    shown: Option<&'static str>,
    child: Option<Child>,
}

impl Indicator {
    pub fn new(commands: UnboundedSender<Command>) -> Self {
        Indicator { commands, shown: None, child: None }
    }

    /// Shows `label`, or removes the indicator for `None`. Does nothing if it already shows that.
    pub fn show(&mut self, label: Option<&'static str>) {
        if label == self.shown {
            return;
        }
        self.hide();
        self.shown = label;
        let Some(label) = label else { return };
        match command(label).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
            Ok(mut child) => {
                if let Some(out) = child.stdout.take() {
                    let commands = self.commands.clone();
                    std::thread::spawn(move || {
                        for line in BufReader::new(out).lines().map_while(Result::ok) {
                            if line.trim().eq_ignore_ascii_case("disconnect") {
                                crate::log!("Disconnect pressed on the indicator");
                                let _ = commands.send(Command::Disconnect);
                            }
                        }
                    });
                }
                self.child = Some(child);
            }
            Err(e) => {
                crate::log!("could not show the session indicator: {e} (`pulse-agent disconnect` still works)")
            }
        }
    }

    fn hide(&mut self) {
        // shortcut: if the agent is force-killed the indicator stays up, poll the parent in the scripts if that bites.
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Indicator {
    fn drop(&mut self) {
        self.hide();
    }
}
