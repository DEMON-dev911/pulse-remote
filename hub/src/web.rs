use crate::{
    db::{self, Db},
    relay::{self, Relay},
};
use axum::{
    extract::{ws::WebSocketUpgrade, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex, MutexGuard,
    },
};

const SESSION_SECS: u64 = 12 * 3600;
const MAX_FAILURES: u32 = 5;
const LOCKOUT_SECS: u64 = 30;

#[derive(rust_embed::RustEmbed)]
#[folder = "../dashboard/dist"]
#[allow_missing = true]
struct Assets;

#[derive(Default)]
struct Auth {
    /// hash(cookie) -> expiry
    sessions: HashMap<String, u64>,
    failures: u32,
    locked_until: u64,
}

#[derive(Clone)]
pub struct App {
    pub db: Arc<Db>,
    ids: Arc<AtomicU32>,
    relay: Arc<Mutex<Relay>>,
    auth: Arc<Mutex<Auth>>,
}

impl App {
    pub fn new(db: Db) -> Self {
        App { db: Arc::new(db), ids: Arc::new(AtomicU32::new(1)), relay: Default::default(), auth: Default::default() }
    }

    pub fn next_id(&self) -> u32 {
        self.ids.fetch_add(1, Ordering::Relaxed)
    }

    pub fn relay(&self) -> MutexGuard<'_, Relay> {
        self.relay.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn auth(&self) -> MutexGuard<'_, Auth> {
        self.auth.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Time left on a login, or None once it has expired or been signed out.
    pub fn login_left(&self, login: &str) -> Option<std::time::Duration> {
        let expires = self.auth().sessions.get(login).copied()?;
        expires.checked_sub(db::now()).filter(|s| *s > 0).map(std::time::Duration::from_secs)
    }

    fn logged_in(&self, headers: &HeaderMap) -> bool {
        session_cookie(headers).is_some_and(|token| self.login_left(&db::hash(token)).is_some())
    }
}

fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::COOKIE)?.to_str().ok()?.split(';').find_map(|c| c.trim().strip_prefix("pulse_session="))
}

/// Browsers send Origin on WebSocket and cross-site requests. It must name this server,
/// otherwise another page open in the same browser could drive the hub with the user's cookie.
fn same_origin(headers: &HeaderMap) -> bool {
    let get = |h| headers.get(h).and_then(|v: &HeaderValue| v.to_str().ok());
    let Some(host) = get(header::HOST) else { return false };
    match get(header::ORIGIN) {
        None => true,
        Some(o) => o.strip_prefix("http://").or_else(|| o.strip_prefix("https://")) == Some(host),
    }
}

fn allowed(app: &App, headers: &HeaderMap) -> Result<(), StatusCode> {
    if !same_origin(headers) {
        Err(StatusCode::FORBIDDEN)
    } else if !app.logged_in(headers) {
        Err(StatusCode::UNAUTHORIZED)
    } else {
        Ok(())
    }
}

fn internal(e: anyhow::Error) -> StatusCode {
    eprintln!("request failed: {e}");
    StatusCode::INTERNAL_SERVER_ERROR
}

#[derive(Deserialize)]
struct Login {
    password: String,
}

async fn login(State(app): State<App>, headers: HeaderMap, Json(body): Json<Login>) -> Result<Response, StatusCode> {
    if !same_origin(&headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    let ok = app.db.check_password(body.password.trim()).map_err(internal)?;
    let mut auth = app.auth();
    let now = db::now();
    if now < auth.locked_until {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    if !ok {
        auth.failures += 1;
        if auth.failures >= MAX_FAILURES {
            auth.failures = 0;
            auth.locked_until = now + LOCKOUT_SECS;
        }
        return Err(StatusCode::UNAUTHORIZED);
    }
    auth.failures = 0;
    auth.sessions.retain(|_, exp| *exp > now);
    let token = db::secret(32);
    auth.sessions.insert(db::hash(&token), now + SESSION_SECS);
    // Behind a TLS proxy the browser's origin is https, and the cookie must never travel without it.
    let https = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()).is_some_and(|o| o.starts_with("https://"));
    let secure = if https { "; Secure" } else { "" };
    let cookie = format!("pulse_session={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_SECS}{secure}");
    Ok(([(header::SET_COOKIE, cookie)], StatusCode::NO_CONTENT).into_response())
}

async fn logout(State(app): State<App>, headers: HeaderMap) -> Result<Response, StatusCode> {
    allowed(&app, &headers)?;
    if let Some(t) = session_cookie(&headers) {
        let login = db::hash(t);
        app.auth().sessions.remove(&login);
        app.relay().drop_login(&login);
    }
    let cookie = "pulse_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0";
    Ok(([(header::SET_COOKIE, cookie)], StatusCode::NO_CONTENT).into_response())
}

async fn devices(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
    allowed(&app, &headers)?;
    let rows = app.db.devices().map_err(internal)?;
    let relay = app.relay();
    let list: Vec<Value> = rows
        .into_iter()
        .map(|(id, hostname, os, last_seen)| {
            let agent = relay.agents.get(&id);
            json!({"id": id, "hostname": hostname, "os": os, "last_seen": last_seen,
                   "online": agent.is_some(), "stats": agent.map(|a| a.stats.clone())})
        })
        .collect();
    Ok(Json(Value::Array(list)))
}

async fn remove_device(State(app): State<App>, headers: HeaderMap, Path(id): Path<String>) -> Result<StatusCode, StatusCode> {
    allowed(&app, &headers)?;
    if !app.db.remove_device(&id).map_err(internal)? {
        return Err(StatusCode::NOT_FOUND);
    }
    app.relay().drop_device(&id);
    app.db.log(&id, "device removed");
    Ok(StatusCode::NO_CONTENT)
}

async fn new_token(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
    allowed(&app, &headers)?;
    Ok(Json(json!({"token": app.db.new_pair_token().map_err(internal)?})))
}

async fn logs(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
    allowed(&app, &headers)?;
    let rows = app.db.logs().map_err(internal)?;
    Ok(Json(rows.into_iter().map(|(ts, device, event)| json!({"ts": ts, "device": device, "event": event})).collect()))
}

async fn agent_ws(State(app): State<App>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(16 << 20).on_upgrade(move |s| relay::agent_socket(app, s))
}

#[derive(Deserialize)]
struct Target {
    device: String,
}

async fn dashboard_ws(
    State(app): State<App>,
    headers: HeaderMap,
    Query(t): Query<Target>,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    allowed(&app, &headers)?;
    let login = db::hash(session_cookie(&headers).ok_or(StatusCode::UNAUTHORIZED)?);
    Ok(ws.max_message_size(1 << 20).on_upgrade(move |s| relay::viewer_socket(app, t.device, login, s)))
}

async fn asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let Some(file) = Assets::get(path) else {
        let msg = if path == "index.html" {
            "Dashboard not built. Run `npm install && npm run build` in the repo, then restart pulse-hub."
        } else {
            "Not found"
        };
        return (StatusCode::NOT_FOUND, msg).into_response();
    };
    let mime = match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    };
    let csp = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; frame-ancestors 'none'";
    ([(header::CONTENT_TYPE, mime), (header::CONTENT_SECURITY_POLICY, csp)], file.data).into_response()
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/devices", get(devices))
        .route("/api/devices/{id}", delete(remove_device))
        .route("/api/tokens", post(new_token))
        .route("/api/logs", get(logs))
        .route("/ws/agent", get(agent_ws))
        .route("/ws/dashboard", get(dashboard_ws))
        .fallback(asset)
        .with_state(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_must_match_host() {
        let h = |origin: Option<&str>| {
            let mut m = HeaderMap::new();
            m.insert(header::HOST, "127.0.0.1:8080".parse().unwrap());
            if let Some(o) = origin {
                m.insert(header::ORIGIN, o.parse().unwrap());
            }
            same_origin(&m)
        };
        assert!(h(None) && h(Some("http://127.0.0.1:8080")));
        assert!(!h(Some("http://evil.example")) && !h(Some("http://127.0.0.1:9999")) && !h(Some("null")));
    }
}
