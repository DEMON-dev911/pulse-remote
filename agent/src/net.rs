//! The hub connection and the viewer sessions on it. All consent rules are enforced here.

use crate::{
    capture::{self, Capture, Quality},
    config::{self, Config},
    indicator::Indicator,
    input, perms,
    term::Term,
};
use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{atomic::Ordering, mpsc::Sender},
    time::{Duration, Instant},
};
use sysinfo::System;
use tokio::{net::TcpStream, sync::mpsc, time::timeout};
use tokio_tungstenite::{tungstenite::Message, MaybeTlsStream, WebSocketStream};

pub const FRAME: u8 = 1;
pub const TERM: u8 = 2;

/// The hub pings every 5 seconds; this much silence means the link is dead.
const HUB_IDLE: Duration = Duration::from_secs(20);
const INPUT_LOG_EVERY: Duration = Duration::from_secs(5);

pub fn binary(session: u32, kind: u8, payload: &[u8]) -> Message {
    let mut v = Vec::with_capacity(payload.len() + 5);
    v.extend_from_slice(&session.to_be_bytes());
    v.push(kind);
    v.extend_from_slice(payload);
    Message::binary(v)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    Disconnect,
    Resume,
    Stop,
}

#[derive(Default)]
struct Session {
    /// Control Mode. Off until the viewer switches it on, and gone with the session.
    control: bool,
    screen: Option<Capture>,
    term: Option<Term>,
    events: u32,
    logged: Option<Instant>,
}

pub struct State {
    sessions: HashMap<u32, Session>,
    /// Set by the kill switch: new sessions are refused until the local user resumes.
    locked: bool,
    input: Sender<input::Cmd>,
    epoch: input::Epoch,
    out: mpsc::Sender<Message>,
    /// Keeps the kill switch on across restarts. None in unit tests.
    lock_file: Option<PathBuf>,
}

impl State {
    pub fn new(input: Sender<input::Cmd>, epoch: input::Epoch, out: mpsc::Sender<Message>, lock_file: Option<PathBuf>) -> Self {
        // Only a definite "no such file" counts as unlocked.
        let locked = lock_file.as_ref().is_some_and(|f| !matches!(f.try_exists(), Ok(false)));
        if locked {
            crate::log!("the kill switch is still on: press r or run `pulse-agent resume` to allow sessions");
        }
        State { sessions: HashMap::new(), locked, input, epoch, out, lock_file }
    }

    fn release_input(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let _ = self.input.send(input::Cmd::ReleaseAll);
    }

    fn end(&mut self, id: u32) {
        if let Some(s) = self.sessions.remove(&id) {
            if s.control {
                self.release_input();
            }
            crate::log!("session {id}: ended");
        }
    }

    fn end_all(&mut self) {
        // Dropping a session stops its capture thread and kills its shell.
        self.sessions.clear();
        self.release_input();
    }

    /// Returns the messages to send to the hub. They never queue behind screen frames.
    fn kill(&mut self) -> Vec<Value> {
        let ids: Vec<u32> = self.sessions.keys().copied().collect();
        self.locked = true;
        if let Some(Err(e)) = self.lock_file.as_ref().map(|f| std::fs::write(f, b"")) {
            crate::log!("could not save the kill switch, it will not survive a restart: {e}");
        }
        self.end_all();
        crate::log!(
            "KILL SWITCH: {} session(s) revoked. New sessions are blocked until you press r or run `pulse-agent resume`.",
            ids.len()
        );
        ids.into_iter().map(|id| json!({"type": "revoked", "session": id})).collect()
    }

    fn resume(&mut self) {
        self.locked = false;
        if let Some(f) = &self.lock_file {
            let _ = std::fs::remove_file(f);
        }
        crate::log!("sessions allowed again");
    }

    /// Applies a local command while there is no hub connection. True means stop.
    fn offline(&mut self, command: Option<Command>) -> bool {
        match command {
            Some(Command::Disconnect) => {
                self.kill();
            }
            Some(Command::Resume) => self.resume(),
            Some(Command::Stop) | None => return true,
        }
        false
    }

    /// Handles one message from the hub and returns an optional reply.
    pub fn handle(&mut self, v: &Value) -> Option<Value> {
        let id = v["session"].as_u64()? as u32;
        let kind = v["type"].as_str()?;
        if kind == "open" {
            if self.locked {
                crate::log!("session {id}: refused (kill switch is on)");
                return Some(json!({"type": "revoked", "session": id}));
            }
            crate::log!("session {id}: dashboard connected");
            self.sessions.insert(id, Session::default());
            return None;
        }
        if kind == "close" {
            self.end(id);
            return None;
        }
        let out = self.out.clone();
        let release = self.input.clone();
        let epoch = self.epoch.clone();
        let s = self.sessions.get_mut(&id)?;
        let num = |k: &str, default: u64| v[k].as_u64().unwrap_or(default);
        match kind {
            "watch" => {
                s.screen = None;
                if !perms::screen_allowed() {
                    crate::log!("session {id}: screen view refused, Screen Recording is not granted");
                    return Some(json!({"type": "error", "session": id,
                        "message": "Screen Recording permission is missing on this laptop. Run `pulse-agent permissions` there."}));
                }
                let q = Quality {
                    fps: num("fps", 10).clamp(1, 30) as u32,
                    quality: num("quality", 60).clamp(10, 95) as u8,
                    max_width: num("width", 1280).min(7680) as u32,
                };
                crate::log!("session {id}: VIEWING THE SCREEN ({} fps, quality {}, width {})", q.fps, q.quality, q.max_width);
                s.screen = Some(capture::start(id, q, out));
            }
            "unwatch" => {
                s.screen = None;
                crate::log!("session {id}: stopped viewing the screen");
            }
            "control" => {
                let on = v["on"] == true;
                if on && !perms::input_allowed() {
                    s.control = false;
                    crate::log!("session {id}: control mode refused, Accessibility is not granted");
                    return Some(json!({"type": "error", "session": id,
                        "message": "Accessibility permission is missing on this laptop. Run `pulse-agent permissions` there."}));
                }
                s.control = on;
                if !on {
                    epoch.fetch_add(1, Ordering::SeqCst);
                    let _ = release.send(input::Cmd::ReleaseAll);
                }
                crate::log!("session {id}: control mode {}", if on { "ON (can use mouse and keyboard)" } else { "off" });
            }
            "input" => {
                if !s.control {
                    return None;
                }
                let Ok(event) = serde_json::from_value::<input::Event>(v.clone()) else { return None };
                s.events += 1;
                if s.logged.is_none_or(|t| t.elapsed() >= INPUT_LOG_EVERY) {
                    crate::log!("session {id}: sending input ({} event(s))", s.events);
                    s.events = 0;
                    s.logged = Some(Instant::now());
                }
                let _ = release.send(input::Cmd::Apply(epoch.load(Ordering::SeqCst), event));
            }
            "term_open" => match Term::spawn(id, num("cols", 80) as u16, num("rows", 24) as u16, out) {
                Ok(t) => {
                    crate::log!("session {id}: OPENED A TERMINAL (full shell access as this user)");
                    s.term = Some(t);
                }
                Err(e) => {
                    crate::log!("session {id}: could not open a terminal: {e}");
                    return Some(json!({"type": "error", "session": id, "message": format!("terminal failed: {e}")}));
                }
            },
            "term_input" => {
                if let (Some(t), Some(data)) = (&s.term, v["data"].as_str()) {
                    t.write(data);
                }
            }
            "term_resize" => {
                if let Some(t) = &s.term {
                    t.resize(num("cols", 80) as u16, num("rows", 24) as u16);
                }
            }
            _ => {}
        }
        None
    }

    /// What the local indicator should say, or None when nobody is viewing or controlling.
    fn activity(&self) -> Option<&'static str> {
        let any = |f: fn(&Session) -> bool| self.sessions.values().any(f);
        if any(|s| s.control) {
            Some("Pulse: being controlled")
        } else if any(|s| s.screen.is_some()) {
            Some("Pulse: screen being viewed")
        } else if any(|s| s.term.is_some()) {
            Some("Pulse: remote terminal open")
        } else {
            None
        }
    }

    fn status(&self, hub: &str, connected: bool) -> Value {
        let sessions: Vec<Value> = self
            .sessions
            .iter()
            .map(|(id, s)| json!({"id": id, "control": s.control, "screen": s.screen.is_some(), "terminal": s.term.is_some()}))
            .collect();
        json!({"pid": std::process::id(), "hub": hub, "connected": connected, "locked": self.locked, "sessions": sessions})
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn open(hub: &str) -> Result<Socket> {
    let url = format!("{}/ws/agent", hub.trim_end_matches('/'));
    let (ws, _) = timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(url))
        .await
        .context("timed out connecting to the hub")??;
    Ok(ws)
}

fn identity() -> (String, String) {
    (
        System::host_name().unwrap_or_else(|_| "unknown".into()),
        System::long_os_version().unwrap_or_else(|_| std::env::consts::OS.into()),
    )
}

pub async fn pair(hub: &str, token: &str) -> Result<Config> {
    let (hostname, os) = identity();
    let mut ws = open(hub).await?;
    ws.send(Message::text(json!({"type": "pair", "token": token, "hostname": hostname, "os": os}).to_string())).await?;
    let reply = timeout(Duration::from_secs(10), ws.next()).await.context("hub did not answer")?;
    let Some(Ok(Message::Text(t))) = reply else { bail!("hub closed the connection while pairing") };
    let v: Value = serde_json::from_str(&t)?;
    match (v["type"].as_str(), v["device_id"].as_str(), v["device_token"].as_str()) {
        (Some("paired"), Some(id), Some(token)) => {
            Ok(Config { hub: hub.into(), device_id: id.into(), device_token: token.into() })
        }
        _ => bail!("pairing rejected: {}", v["reason"].as_str().unwrap_or("unknown error")),
    }
}

enum End {
    Stop,
    Lost(String),
    Denied(String),
}

/// Connects, serves sessions and reconnects until told to stop.
pub async fn run(
    cfg: Config,
    local: mpsc::UnboundedSender<Command>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    input: Sender<input::Cmd>,
    epoch: input::Epoch,
) -> Result<()> {
    let mut indicator = Indicator::new(local);
    let (out, mut frames) = mpsc::channel::<Message>(4);
    let mut state = State::new(input, epoch, out, Some(config::lock_path()?));
    let mut backoff = 1;
    loop {
        config::write_status(&state.status(&cfg.hub, false));
        // Connecting can take seconds, and stop or the kill switch must still work meanwhile.
        let connecting = open(&cfg.hub);
        tokio::pin!(connecting);
        let opened = loop {
            tokio::select! {
                r = &mut connecting => break r,
                c = commands.recv() => if state.offline(c) { return Ok(()) },
            }
        };
        let end = match opened {
            Ok(ws) => {
                backoff = 1;
                serve(ws, &cfg, &mut state, &mut indicator, &mut commands, &mut frames).await
            }
            Err(e) => End::Lost(e.to_string()),
        };
        state.end_all();
        indicator.show(None);
        // Anything still queued belongs to sessions that no longer exist.
        while frames.try_recv().is_ok() {}
        match end {
            End::Stop => return Ok(()),
            // Exit successfully so the service manager does not keep restarting a revoked device.
            End::Denied(reason) => {
                crate::log!("the hub refused this device ({reason}). Pair it again with a new token.");
                return Ok(());
            }
            End::Lost(why) => crate::log!("hub unreachable: {why}. Retrying in {backoff}s."),
        }
        let wait = tokio::time::sleep(Duration::from_secs(backoff));
        tokio::pin!(wait);
        loop {
            tokio::select! {
                _ = &mut wait => break,
                c = commands.recv() => if state.offline(c) { return Ok(()) },
            }
        }
        backoff = (backoff * 2).min(30);
    }
}

async fn serve(
    ws: Socket,
    cfg: &Config,
    state: &mut State,
    indicator: &mut Indicator,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    frames: &mut mpsc::Receiver<Message>,
) -> End {
    let (mut sink, mut stream) = ws.split();
    let (control, mut control_rx) = mpsc::unbounded_channel::<Message>();
    let (hostname, os) = identity();
    let hello = json!({"type": "auth", "device_id": cfg.device_id, "device_token": cfg.device_token,
                       "hostname": hostname, "os": os});
    let _ = control.send(Message::text(hello.to_string()));

    // Sending runs apart from the command loop, so a slow network cannot delay the kill switch.
    let writer = async {
        loop {
            let msg = tokio::select! {
                biased;
                m = control_rx.recv() => m,
                m = frames.recv() => m,
            };
            let Some(msg) = msg else { break };
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    };

    let reader = async {
        let Ok(mut system) = System::new() else { return End::Lost("system information is unavailable".into()) };
        let mut tick = tokio::time::interval(Duration::from_secs(3));
        let mut idle = Instant::now();
        let mut announced = false;
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    if idle.elapsed() > HUB_IDLE {
                        return End::Lost("no response from the hub".into());
                    }
                    system.refresh_cpu_usage();
                    system.refresh_memory();
                    let stats = json!({"type": "stats", "cpu": system.global_cpu_usage(), "mem_used": system.used_memory(),
                                       "mem_total": system.total_memory(), "uptime": System::uptime().unwrap_or(0)});
                    let _ = control.send(Message::text(stats.to_string()));
                }
                msg = stream.next() => {
                    idle = Instant::now();
                    match msg {
                        Some(Ok(Message::Text(t))) => {
                            let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                            if v["type"] == "denied" {
                                return End::Denied(v["reason"].as_str().unwrap_or("denied").into());
                            }
                            if let Some(reply) = state.handle(&v) {
                                let _ = control.send(Message::text(reply.to_string()));
                            }
                            indicator.show(state.activity());
                            // Keystrokes change nothing in the status file.
                            if !matches!(v["type"].as_str(), Some("input" | "term_input" | "term_resize")) {
                                config::write_status(&state.status(&cfg.hub, true));
                            }
                        }
                        Some(Ok(_)) => {
                            // The first ping proves the hub accepted us.
                            if !announced {
                                announced = true;
                                crate::log!("connected to {}", cfg.hub);
                                config::write_status(&state.status(&cfg.hub, true));
                            }
                        }
                        Some(Err(e)) => return End::Lost(e.to_string()),
                        None => return End::Lost("connection closed".into()),
                    }
                }
                c = commands.recv() => {
                    match c {
                        Some(Command::Disconnect) => {
                            for m in state.kill() {
                                let _ = control.send(Message::text(m.to_string()));
                            }
                        }
                        Some(Command::Resume) => state.resume(),
                        Some(Command::Stop) | None => return End::Stop,
                    }
                    indicator.show(state.activity());
                    config::write_status(&state.status(&cfg.hub, true));
                }
            }
        }
    };

    tokio::pin!(writer, reader);
    tokio::select! {
        end = &mut reader => end,
        // A denial can arrive just before the socket closes, so let the reader see it.
        _ = &mut writer => timeout(Duration::from_secs(2), reader).await.unwrap_or(End::Lost("send failed".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> (State, std::sync::mpsc::Receiver<input::Cmd>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (State::new(tx, Default::default(), mpsc::channel(4).0, None), rx)
    }

    fn applied(rx: &std::sync::mpsc::Receiver<input::Cmd>) -> usize {
        rx.try_iter().filter(|c| matches!(c, input::Cmd::Apply(..))).count()
    }

    #[test]
    fn input_needs_control_mode_and_a_live_session() {
        let (mut s, rx) = state();
        let event = json!({"type": "input", "session": 1, "event": "move", "x": 0.5, "y": 0.5});
        s.handle(&event);
        s.handle(&json!({"type": "open", "session": 1}));
        s.handle(&event);
        assert_eq!(applied(&rx), 0, "view only by default");

        // Set directly: turning it on over the wire also needs the OS permission.
        s.sessions.get_mut(&1).unwrap().control = true;
        s.handle(&event);
        assert_eq!(applied(&rx), 1);

        s.handle(&json!({"type": "control", "session": 1, "on": false}));
        s.handle(&event);
        assert_eq!(applied(&rx), 0);
    }

    #[test]
    fn kill_switch_survives_a_restart() {
        let file = std::env::temp_dir().join(format!("pulse-lock-{}", std::process::id()));
        let start = || State::new(std::sync::mpsc::channel().0, Default::default(), mpsc::channel(4).0, Some(file.clone()));
        start().kill();
        let mut again = start();
        assert!(again.locked);
        again.resume();
        assert!(!start().locked);
    }

    #[test]
    fn kill_switch_revokes_and_blocks_until_resumed() {
        let (mut s, rx) = state();
        s.handle(&json!({"type": "open", "session": 1}));
        s.sessions.get_mut(&1).unwrap().control = true;
        s.handle(&json!({"type": "input", "session": 1, "event": "move"}));
        let Some(input::Cmd::Apply(queued, _)) = rx.try_iter().next() else { panic!("no input queued") };
        let sent = s.kill();
        assert_eq!(sent, vec![json!({"type": "revoked", "session": 1})]);
        assert!(s.sessions.is_empty());
        assert!(rx.try_iter().any(|c| matches!(c, input::Cmd::ReleaseAll)));
        assert_ne!(queued, s.epoch.load(Ordering::SeqCst), "queued input is stale after a kill");

        let reply = s.handle(&json!({"type": "open", "session": 2})).unwrap();
        assert_eq!(reply["type"], "revoked");
        assert!(s.sessions.is_empty());
        s.locked = false;
        assert!(s.handle(&json!({"type": "open", "session": 3})).is_none());
    }
}
