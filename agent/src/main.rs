use std::{
    fs::File,
    io::{IsTerminal, Write},
    net::IpAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::{Duration, Instant},
};

static RAW: AtomicBool = AtomicBool::new(false);
/// Set while the agent runs; every line it prints is also kept here.
static AUDIT: OnceLock<File> = OnceLock::new();

/// Every consent-relevant event goes through here, so the local user sees it.
macro_rules! log {
    ($($arg:tt)*) => { $crate::print_log(format_args!($($arg)*)) };
}
pub(crate) use log;

pub(crate) fn print_log(args: std::fmt::Arguments) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let line = format!("[{} UTC] {args}", timestamp(now));
    // Raw mode (for the kill-switch key) needs an explicit carriage return.
    let end = if RAW.load(Ordering::Relaxed) { "\r\n" } else { "\n" };
    // Ignore errors: a background service may have no usable stdout.
    let _ = write!(std::io::stdout(), "{line}{end}").and_then(|()| std::io::stdout().flush());
    if let Some(mut file) = AUDIT.get() {
        let _ = writeln!(file, "{line}");
    }
}

/// Unix seconds as `YYYY-MM-DD HH:MM:SS` (Howard Hinnant's civil-from-days).
fn timestamp(secs: u64) -> String {
    let (days, rest) = ((secs / 86400) as i64, secs % 86400);
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", rest / 3600, rest / 60 % 60, rest % 60)
}

mod capture;
mod config;
mod indicator;
mod input;
mod net;
mod perms;
mod service;
mod term;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use net::Command;
use tokio::sync::mpsc;

#[derive(Parser)]
#[command(name = "pulse-agent", version, about = "Pulse Remote device agent")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Pair this laptop with a hub, then run in this terminal
    Pair {
        /// e.g. ws://100.101.102.103:8080
        #[arg(long)]
        hub: String,
        /// One-time code from `pulse-hub token new`
        #[arg(long)]
        token: String,
        /// Allow unencrypted ws:// to a host that is not private
        #[arg(long)]
        insecure: bool,
    },
    /// Run in this terminal
    Run {
        /// Used by the Windows logon task to hide its console window
        #[arg(long, hide = true)]
        background: bool,
    },
    /// Register as a background service and start it (also starts at login)
    Start,
    /// Stop the running agent
    Stop,
    /// Show whether the agent is running and who is connected
    Status,
    /// Kill switch: revoke all sessions and block new ones
    Disconnect,
    /// Allow sessions again after `disconnect`
    Resume,
    /// Check the OS permissions
    Permissions,
    /// Stop, remove the background service and delete this device's credentials
    Uninstall,
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Pair { hub, token, insecure } => {
            if !hub.starts_with("ws://") && !hub.starts_with("wss://") {
                bail!("--hub must start with ws:// or wss://");
            }
            if !insecure && !safe_transport(&hub) {
                bail!("ws:// is unencrypted and {hub} is not a private address. Use wss://, or pass --insecure.");
            }
            if config::is_running()? {
                bail!("an agent is already running: `pulse-agent stop` first");
            }
            let cfg = runtime()?.block_on(net::pair(&hub, &token))?;
            config::save(&cfg)?;
            println!("Paired with {hub}.");
            perms::report(true);
            run(cfg)
        }
        Cmd::Run { background } => {
            if background {
                detach_console();
            }
            let cfg = config::load()?;
            perms::report(false);
            run(cfg)
        }
        Cmd::Start => service::start(),
        Cmd::Stop => {
            println!("{}", if stop()? { "Stopped." } else { "Not running." });
            Ok(())
        }
        Cmd::Uninstall => uninstall(),
        Cmd::Status => status(),
        Cmd::Disconnect => tell("disconnect", "All sessions revoked. New ones are blocked until `pulse-agent resume`."),
        Cmd::Resume => tell("resume", "Sessions are allowed again."),
        Cmd::Permissions => {
            perms::report(true);
            Ok(())
        }
    }
}

/// wss://, or ws:// to a host on this machine, the LAN or the tailnet.
fn safe_transport(hub: &str) -> bool {
    let Some(rest) = hub.strip_prefix("ws://") else { return hub.starts_with("wss://") };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // `user@host` would make the text before the @ look like the host.
    if authority.contains('@') {
        return false;
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v)) => {
            let [a, b, ..] = v.octets();
            v.is_loopback() || v.is_private() || v.is_link_local() || (a == 100 && (64..128).contains(&b))
        }
        Ok(IpAddr::V6(v)) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00,
        // Names that only resolve privately: localhost, mDNS, Tailscale and single-label hosts.
        Err(_) => !host.is_empty() && (!host.contains('.') || host.ends_with(".local") || host.ends_with(".ts.net")),
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    // Needed for wss://. `ring` builds everywhere without cmake or NASM, unlike the post-quantum provider.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    Ok(tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?)
}

fn tell(cmd: &str, done: &str) -> Result<()> {
    if !config::is_running()? {
        let lock = config::lock_path()?;
        if cmd == "disconnect" {
            std::fs::write(lock, b"")?;
        } else if let Err(e) = std::fs::remove_file(lock) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(e.into());
            }
        }
        println!("The agent is not running. {done}");
        return Ok(());
    }
    config::send_command(cmd)?;
    let asked = Instant::now();
    // The agent deletes the request file once it has read it.
    while config::dir()?.join(format!("cmd-{cmd}")).exists() {
        if asked.elapsed() > Duration::from_secs(5) {
            bail!("the agent did not respond. Try `pulse-agent stop`, or kill the process.");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("{done}");
    Ok(())
}

fn status() -> Result<()> {
    let paired = config::load();
    if !config::is_running()? {
        match paired {
            Ok(c) => println!("Stopped. Paired with {}.", c.hub),
            Err(_) => println!("Stopped. Not paired."),
        }
        return Ok(());
    }
    let s = config::read_status().unwrap_or_default();
    println!("Running (pid {}), hub {}", s["pid"], s["hub"].as_str().unwrap_or("?"));
    println!("Connected: {}", if s["connected"] == true { "yes" } else { "no" });
    if s["locked"] == true {
        println!("Kill switch is ON: sessions are blocked (`pulse-agent resume`)");
    }
    let sessions = s["sessions"].as_array().cloned().unwrap_or_default();
    println!("Active sessions: {}", sessions.len());
    for x in sessions {
        println!("  #{}: screen={} control={} terminal={}", x["id"], x["screen"], x["control"], x["terminal"]);
    }
    println!("Audit log: {}", config::log_path()?.display());
    Ok(())
}

/// False if nothing was running.
fn stop() -> Result<bool> {
    if !config::is_running()? {
        return Ok(false);
    }
    config::send_command("stop")?;
    let asked = Instant::now();
    while config::is_running()? {
        if asked.elapsed() > Duration::from_secs(5) {
            bail!("the agent did not stop within 5 seconds");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(true)
}

fn uninstall() -> Result<()> {
    stop()?;
    service::remove()?;
    config::forget()?;
    println!("Removed the background service and this laptop's credentials.");
    println!("Kept the audit log: {}", config::log_path()?.display());
    println!("Also remove the laptop in the dashboard, and delete the program if you like: {}", std::env::current_exe()?.display());
    Ok(())
}

fn detach_console() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn FreeConsole() -> i32;
        }
        unsafe { FreeConsole() };
    }
}

/// Reads the kill-switch key. Only used when there is an interactive terminal.
fn watch_keys(commands: mpsc::UnboundedSender<Command>) {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    if !std::io::stdin().is_terminal() || crossterm::terminal::enable_raw_mode().is_err() {
        return;
    }
    RAW.store(true, Ordering::Relaxed);
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::terminal::disable_raw_mode();
        default_hook(info);
    }));
    log!("keys:  k = KILL all sessions   r = allow sessions again   q = quit");
    std::thread::spawn(move || {
        while let Ok(event) = crossterm::event::read() {
            let Event::Key(key) = event else { continue };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            let ctrl_c = key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c');
            let command = match key.code {
                _ if ctrl_c => Command::Stop,
                KeyCode::Char('k' | 'K') => Command::Disconnect,
                KeyCode::Char('r' | 'R') => Command::Resume,
                KeyCode::Char('q' | 'Q') => Command::Stop,
                _ => continue,
            };
            if commands.send(command).is_err() {
                break;
            }
        }
    });
}

async fn watch_mailbox(commands: mpsc::UnboundedSender<Command>) {
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    loop {
        tick.tick().await;
        for (name, command) in [("disconnect", Command::Disconnect), ("resume", Command::Resume), ("stop", Command::Stop)] {
            if config::take_command(name) && commands.send(command).is_err() {
                return;
            }
        }
    }
}

fn run(cfg: config::Config) -> Result<()> {
    let Some(_lock) = config::try_lock()? else { bail!("an agent is already running") };
    // Requests left over from an earlier run must not apply to this one.
    for stale in ["disconnect", "resume", "stop"] {
        config::take_command(stale);
    }
    if AUDIT.set(config::audit_log()?).is_err() {
        bail!("the audit log is already open");
    }
    let runtime = runtime()?;
    let (commands, commands_rx) = mpsc::unbounded_channel();
    let (input, input_rx) = std::sync::mpsc::channel();
    watch_keys(commands.clone());

    let epoch = input::Epoch::default();
    let network_epoch = epoch.clone();
    let network = std::thread::spawn(move || {
        runtime.block_on(async move {
            tokio::spawn(watch_mailbox(commands.clone()));
            net::run(cfg, commands, commands_rx, input, network_epoch).await
        })
    });
    // Returns when the network side drops its end, after releasing any held keys.
    input::run(input_rx, epoch);

    let result = network.join().map_err(|_| anyhow::anyhow!("the network thread crashed"))?;
    if RAW.swap(false, Ordering::Relaxed) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    log!("agent stopped");
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn cleartext_only_to_private_hosts() {
        for ok in ["ws://127.0.0.1:8080", "ws://[::1]:8080", "ws://100.101.1.2:8080", "ws://192.168.1.4", "ws://mac.local:1", "ws://box.tail1.ts.net", "wss://example.com"] {
            assert!(super::safe_transport(ok), "{ok}");
        }
        for no in ["ws://example.com", "ws://8.8.8.8:8080", "ws://127.0.0.1@evil.com", "ws://", "http://127.0.0.1"] {
            assert!(!super::safe_transport(no), "{no}");
        }
    }

    #[test]
    fn timestamps_are_calendar_dates() {
        assert_eq!(super::timestamp(0), "1970-01-01 00:00:00");
        assert_eq!(super::timestamp(951_782_400), "2000-02-29 00:00:00");
        assert_eq!(super::timestamp(1_798_502_399), "2026-12-28 23:59:59");
    }
}
