//! Routes messages between one agent socket and the dashboard sockets watching it.

use crate::web::App;
use axum::extract::ws::{Message, WebSocket};
use futures_util::{stream::SplitSink, SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch, Notify},
    time::timeout,
};

const QUEUE: usize = 256;
/// Agents report every 3 seconds; this much silence means the link is dead.
const AGENT_IDLE: Duration = Duration::from_secs(15);
const SEND_TIMEOUT: Duration = Duration::from_secs(15);
const FRAME: u8 = 1;

pub struct Agent {
    conn: u32,
    tx: mpsc::Sender<Message>,
    pub stats: Value,
}

struct Viewer {
    device: String,
    /// Hash of the login that opened it.
    login: String,
    /// Ends the whole socket task at once, even if it is stuck sending or receiving.
    kick: Arc<Notify>,
    tx: mpsc::Sender<Message>,
    /// Latest-wins: a slow browser skips frames instead of building a backlog.
    frame: watch::Sender<Message>,
}

#[derive(Default)]
pub struct Relay {
    pub agents: HashMap<String, Agent>,
    viewers: HashMap<u32, Viewer>,
}

impl Relay {
    pub fn drop_login(&mut self, login: &str) {
        self.viewers.retain(|_, v| {
            let keep = v.login != login;
            if !keep {
                v.kick.notify_one();
            }
            keep
        });
    }

    /// Dropping the senders closes the matching sockets.
    pub fn drop_device(&mut self, device: &str) {
        self.agents.remove(device);
        self.viewers.retain(|_, v| v.device != device);
    }
}

async fn send(sink: &mut SplitSink<WebSocket, Message>, msg: Message) -> bool {
    matches!(timeout(SEND_TIMEOUT, sink.send(msg)).await, Ok(Ok(())))
}

fn text(v: Value) -> Message {
    Message::text(v.to_string())
}

pub async fn agent_socket(app: App, mut ws: WebSocket) {
    let Ok(Some(Ok(Message::Text(first)))) = timeout(Duration::from_secs(10), ws.recv()).await else { return };
    let Ok(hello) = serde_json::from_str::<Value>(&first) else { return };
    let field = |k: &str| hello[k].as_str().unwrap_or("").chars().take(128).collect::<String>();
    let (hostname, os) = (field("hostname"), field("os"));

    if hello["type"] == "pair" {
        let reply = match app.db.pair(&field("token"), &hostname, &os) {
            Ok(Some((id, token))) => {
                app.db.log(&id, "paired");
                json!({"type": "paired", "device_id": id, "device_token": token})
            }
            Ok(None) => json!({"type": "denied", "reason": "pairing token is invalid, used or expired"}),
            Err(e) => {
                eprintln!("pairing failed: {e}");
                json!({"type": "error", "reason": "hub database error"})
            }
        };
        let _ = ws.send(text(reply)).await;
        return;
    }
    if hello["type"] != "auth" {
        return;
    }

    let id = field("device_id");
    match app.db.check_device(&id, &field("device_token"), &hostname, &os) {
        Ok(true) => {}
        Ok(false) => {
            let _ = ws.send(text(json!({"type": "denied", "reason": "unknown or removed device"}))).await;
            return;
        }
        Err(e) => return eprintln!("device check failed: {e}"),
    }

    let conn = app.next_id();
    let (tx, mut rx) = mpsc::channel::<Message>(QUEUE);
    {
        let mut relay = app.relay();
        relay.drop_device(&id);
        relay.agents.insert(id.clone(), Agent { conn, tx, stats: Value::Null });
    }
    app.db.log(&id, "agent online");

    let (mut sink, mut stream) = ws.split();
    let writer = async move {
        let mut ping = tokio::time::interval(Duration::from_secs(5));
        loop {
            let msg = tokio::select! {
                m = rx.recv() => match m { Some(m) => m, None => break },
                _ = ping.tick() => Message::Ping(Default::default()),
            };
            if !send(&mut sink, msg).await {
                break;
            }
        }
    };
    let reader = async {
        while let Ok(Some(Ok(msg))) = timeout(AGENT_IDLE, stream.next()).await {
            from_agent(&app, &id, msg).await;
        }
    };
    tokio::select! { _ = writer => {}, _ = reader => {} }

    let mut relay = app.relay();
    if relay.agents.get(&id).is_some_and(|a| a.conn == conn) {
        relay.drop_device(&id);
        drop(relay);
        let _ = app.db.touch(&id);
        app.db.log(&id, "agent offline");
    }
}

async fn from_agent(app: &App, device: &str, msg: Message) {
    let mut revoked = false;
    let (session, out) = match msg {
        Message::Text(t) => {
            let Ok(v) = serde_json::from_str::<Value>(&t) else { return };
            if v["type"] == "stats" {
                if let Some(a) = app.relay().agents.get_mut(device) {
                    a.stats = v;
                }
                let _ = app.db.touch(device);
                return;
            }
            let Some(session) = v["session"].as_u64() else { return };
            revoked = v["type"] == "revoked";
            (session as u32, Message::Text(t))
        }
        // [u32 session][u8 kind][payload] -> the browser gets [u8 kind][payload]
        Message::Binary(b) if b.len() > 4 => {
            (u32::from_be_bytes([b[0], b[1], b[2], b[3]]), Message::Binary(b.slice(4..)))
        }
        _ => return,
    };
    let tx = {
        let relay = app.relay();
        // An agent may only talk to viewers of its own device.
        let Some(viewer) = relay.viewers.get(&session).filter(|v| v.device == device) else { return };
        if matches!(&out, Message::Binary(b) if b[0] == FRAME) {
            viewer.frame.send_replace(out);
            return;
        }
        viewer.tx.clone()
    };
    // Terminal output must not lose bytes, so wait for room: that slows the shell down to the
    // browser's pace. Only a viewer that stays stuck is dropped.
    // shortcut: this also pauses the same device's other sessions while waiting, split per session if that hurts.
    let delivered = matches!(timeout(SEND_TIMEOUT, tx.send(out)).await, Ok(Ok(())));
    // Revocation is enforced here too, not left to the browser.
    if !delivered || revoked {
        app.relay().viewers.remove(&session);
    }
}

pub async fn viewer_socket(app: App, device: String, login: String, mut ws: WebSocket) {
    let session = app.next_id();
    let (tx, mut rx) = mpsc::channel::<Message>(QUEUE);
    let (frame, mut frames) = watch::channel(Message::text(""));
    let kick = Arc::new(Notify::new());
    let agent = {
        let mut relay = app.relay();
        let agent = relay.agents.get(&device).map(|a| a.tx.clone());
        if agent.is_some() {
            relay.viewers.insert(session, Viewer { device: device.clone(), login: login.clone(), kick: kick.clone(), tx, frame });
        }
        agent
    };
    let Some(agent) = agent else {
        let _ = ws.send(text(json!({"type": "error", "message": "device is offline"}))).await;
        return;
    };
    // Checked after registering: a sign-out in between has either removed the login or will kick us.
    let Some(expires_in) = app.login_left(&login) else {
        app.relay().viewers.remove(&session);
        return;
    };
    if agent.send(text(json!({"type": "open", "session": session}))).await.is_err() {
        app.relay().viewers.remove(&session);
        return;
    }
    app.db.log(&device, "dashboard session opened");

    let (mut sink, mut stream) = ws.split();
    let writer = async {
        loop {
            let msg = tokio::select! {
                // Queued messages (errors, "revoked") go out before the socket is closed.
                biased;
                m = rx.recv() => match m { Some(m) => m, None => break },
                Ok(()) = frames.changed() => frames.borrow_and_update().clone(),
            };
            if !send(&mut sink, msg).await {
                break;
            }
        }
        let _ = timeout(Duration::from_secs(2), sink.close()).await;
    };
    let reader = async {
        while let Some(Ok(msg)) = stream.next().await {
            let Message::Text(t) = msg else { continue };
            let Ok(mut v) = serde_json::from_str::<Value>(&t) else { continue };
            let note = match v["type"].as_str() {
                Some("watch") => Some("screen view started"),
                Some("term_open") => Some("terminal opened"),
                Some("control") if v["on"] == true => Some("control mode enabled"),
                Some("control" | "unwatch" | "input" | "term_input" | "term_resize") => None,
                // "open" and "close" belong to the hub; a browser may not forge them.
                _ => continue,
            };
            if let Some(note) = note {
                app.db.log(&device, note);
            }
            v["session"] = session.into();
            if agent.send(text(v)).await.is_err() {
                break;
            }
        }
    };
    tokio::select! { _ = writer => {}, _ = reader => {}, _ = kick.notified() => {}, _ = tokio::time::sleep(expires_in) => {} }

    app.relay().viewers.remove(&session);
    let _ = agent.send(text(json!({"type": "close", "session": session}))).await;
    app.db.log(&device, "dashboard session closed");
}
