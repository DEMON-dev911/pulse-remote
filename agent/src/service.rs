//! Background service: a launchd agent, a `systemd --user` unit or a Task Scheduler logon task.
//! All three run `pulse-agent run` as the logged-in user, never as root.

use crate::config;
use anyhow::{bail, Context, Result};
use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

/// A custom data directory gets its own name, so a test install cannot replace the real one.
fn custom_dir() -> Option<String> {
    std::env::var("PULSE_AGENT_DIR").ok()
}

fn run(program: &str, args: &[&str]) -> Result<()> {
    let out = Command::new(program).args(args).output().with_context(|| format!("could not run {program}"))?;
    if !out.status.success() {
        bail!("{program} {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;
    use std::path::PathBuf;

    fn label() -> &'static str {
        if custom_dir().is_some() { "dev.pulse-remote.agent-custom" } else { "dev.pulse-remote.agent" }
    }

    pub fn file() -> Result<PathBuf> {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(home).join("Library/LaunchAgents").join(format!("{}.plist", label())))
    }

    fn domain() -> Result<String> {
        let uid = Command::new("id").arg("-u").output()?;
        Ok(format!("gui/{}", String::from_utf8_lossy(&uid.stdout).trim()))
    }

    fn xml(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }

    pub fn definition(exe: &Path, log: &Path, dir: Option<&str>) -> String {
        let env = dir.map_or_else(String::new, |d| {
            format!("  <key>EnvironmentVariables</key>\n  <dict><key>PULSE_AGENT_DIR</key><string>{}</string></dict>\n", xml(d))
        });
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{}</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>run</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>StandardErrorPath</key><string>{}</string>
{env}</dict>
</plist>
"#,
            label(),
            xml(&exe.to_string_lossy()),
            xml(&log.to_string_lossy()),
        )
    }

    pub fn start(exe: &Path) -> Result<()> {
        let file = file()?;
        std::fs::create_dir_all(file.parent().context("no LaunchAgents directory")?)?;
        std::fs::write(&file, definition(exe, &config::log_path()?, custom_dir().as_deref()))?;
        let domain = domain()?;
        let _ = run("launchctl", &["bootout", &format!("{domain}/{}", label())]);
        let path = file.to_string_lossy();
        // Unloading is asynchronous, so an immediate reload can fail once or twice.
        let mut result = run("launchctl", &["bootstrap", &domain, &path]);
        for _ in 0..10 {
            if result.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(300));
            result = run("launchctl", &["bootstrap", &domain, &path]);
        }
        result
    }

    pub fn remove() -> Result<()> {
        let _ = run("launchctl", &["bootout", &format!("{}/{}", domain()?, label())]);
        let file = file()?;
        if file.exists() {
            std::fs::remove_file(file)?;
        }
        Ok(())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod os {
    use super::*;
    use std::path::PathBuf;

    fn unit() -> &'static str {
        if custom_dir().is_some() { "pulse-agent-custom.service" } else { "pulse-agent.service" }
    }

    pub fn file() -> Result<PathBuf> {
        let base = match std::env::var_os("XDG_CONFIG_HOME") {
            Some(d) => PathBuf::from(d),
            None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config"),
        };
        Ok(base.join("systemd/user").join(unit()))
    }

    /// systemd expands `%` and understands backslash escapes inside quotes.
    fn quoted(s: &str) -> String {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%"))
    }

    pub fn definition(exe: &Path, log: &Path, dir: Option<&str>) -> String {
        // The service manager may not know the desktop session, which capture and input need.
        let mut env: String = ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "XDG_SESSION_TYPE"]
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| format!("Environment={}\n", quoted(&format!("{k}={v}")))))
            .collect();
        if let Some(d) = dir {
            env.push_str(&format!("Environment={}\n", quoted(&format!("PULSE_AGENT_DIR={d}"))));
        }
        format!(
            "[Unit]\nDescription=Pulse Remote agent\nAfter=graphical-session.target\n\n[Service]\nExecStart={} run\n\
             Restart=on-failure\nRestartSec=5\nStandardError=append:{}\n{env}\n[Install]\nWantedBy=default.target\n",
            quoted(&exe.to_string_lossy()),
            log.to_string_lossy().replace('%', "%%"),
        )
    }

    pub fn start(exe: &Path) -> Result<()> {
        let file = file()?;
        std::fs::create_dir_all(file.parent().context("no systemd directory")?)?;
        std::fs::write(&file, definition(exe, &config::log_path()?, custom_dir().as_deref()))?;
        run("systemctl", &["--user", "daemon-reload"])?;
        run("systemctl", &["--user", "enable", unit()])?;
        run("systemctl", &["--user", "restart", unit()])
    }

    pub fn remove() -> Result<()> {
        let file = file()?;
        if file.exists() {
            let _ = run("systemctl", &["--user", "disable", "--now", unit()]);
            std::fs::remove_file(file)?;
            let _ = run("systemctl", &["--user", "daemon-reload"]);
        }
        Ok(())
    }
}

#[cfg(windows)]
mod os {
    use super::*;

    fn task() -> &'static str {
        if custom_dir().is_some() { "PulseRemoteAgentCustom" } else { "PulseRemoteAgent" }
    }

    fn powershell(script: &str) -> Result<()> {
        run("powershell.exe", &["-NoProfile", "-Command", &format!("$ErrorActionPreference='Stop'; {script}")])
    }

    fn quoted(s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }

    /// `--background` makes the agent drop its console window.
    pub fn definition(exe: &Path, _log: &Path, _dir: Option<&str>) -> String {
        format!(
            "$a = New-ScheduledTaskAction -Execute {} -Argument 'run --background'; \
             $t = New-ScheduledTaskTrigger -AtLogOn -User \"$env:USERDOMAIN\\$env:USERNAME\"; \
             $s = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries; \
             Register-ScheduledTask -TaskName {} -Action $a -Trigger $t -Settings $s -Force | Out-Null",
            quoted(&exe.to_string_lossy()),
            quoted(task()),
        )
    }

    pub fn start(exe: &Path) -> Result<()> {
        // Scheduled tasks start with the user's saved environment, not this terminal's.
        if custom_dir().is_some() {
            bail!("the background service does not support PULSE_AGENT_DIR on Windows");
        }
        powershell(&definition(exe, &config::log_path()?, None))?;
        powershell(&format!("Start-ScheduledTask -TaskName {}", quoted(task())))
    }

    pub fn remove() -> Result<()> {
        powershell(&format!(
            "if (Get-ScheduledTask -TaskName {0} -ErrorAction SilentlyContinue) {{ Unregister-ScheduledTask -TaskName {0} -Confirm:$false }}",
            quoted(task())
        ))
    }
}

pub fn start() -> Result<()> {
    config::load()?;
    if config::is_running()? {
        bail!("already running: `pulse-agent stop` first");
    }
    let exe = std::env::current_exe()?;
    os::start(&exe)?;
    let asked = Instant::now();
    while !config::is_running()? {
        if asked.elapsed() > Duration::from_secs(10) {
            bail!("the service was registered but the agent did not start, see {}", config::log_path()?.display());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("Running in the background. It also starts when you log in.");
    println!("Audit log: {}", config::log_path()?.display());
    println!("Stop: pulse-agent stop    Revoke sessions: pulse-agent disconnect    Remove: pulse-agent uninstall");
    Ok(())
}

pub fn remove() -> Result<()> {
    os::remove()
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn service_runs_the_agent_and_escapes_paths() {
        let d = os::definition(Path::new("/opt/a & b/pulse-agent"), Path::new("/tmp/audit.log"), Some("/tmp/x"));
        assert!(d.contains("run") && d.contains("PULSE_AGENT_DIR") && d.contains("audit.log"));
        if cfg!(target_os = "macos") {
            assert!(d.contains("/opt/a &amp; b/pulse-agent"));
        } else {
            assert!(d.contains("\"/opt/a & b/pulse-agent\" run"));
        }
    }
}
