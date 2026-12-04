//! Web dashboard and config editor: a small REST API, a WebSocket event stream, and embedded
//! static pages. Only reachable from this machine (see [`local_only`]).

mod config_api;

use crate::engine::{Command, Engine, Event, RunStatus, TaskStatus};
use crate::logs::LogLine;
use crate::metrics::{History, Sample};
use crate::plan::Plan;
use crate::ports::{self, DevTools};
use crate::reload::ConfigSource;
use anyhow::{Context, Result};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::{Mutex, broadcast};

const INDEX_HTML: &str = include_str!("assets/index.html");
const EDITOR_HTML: &str = include_str!("assets/editor.html");
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const ASSETS: &[(&str, &str, &str)] = &[
    ("/app.js", JS, include_str!("assets/app.js")),
    ("/app.css", CSS, include_str!("assets/app.css")),
    ("/graph.js", JS, include_str!("assets/graph.js")),
    ("/usage.js", JS, include_str!("assets/usage.js")),
    ("/editor.js", JS, include_str!("assets/editor.js")),
    ("/editor.css", CSS, include_str!("assets/editor.css")),
    ("/config-doc.js", JS, include_str!("assets/config-doc.js")),
    ("/schema.js", JS, include_str!("assets/schema.js")),
    ("/highlight.js", JS, include_str!("assets/highlight.js")),
    ("/router.js", JS, include_str!("assets/router.js")),
    (
        "/vendor/yaml.mjs",
        JS,
        include_str!("assets/vendor/yaml.mjs"),
    ),
];
const DEFAULT_TAIL: usize = 2000;

/// What the server is attached to: a running engine (dashboard + editor with apply), or just a
/// config file (`procgraph edit`).
#[derive(Clone)]
pub struct AppState {
    engine: Option<Engine>,
    source: Arc<ConfigSource>,
    /// Serializes saves so the version check and the write can't interleave.
    save_lock: Arc<Mutex<()>>,
}

impl AppState {
    pub fn run(engine: Engine, source: ConfigSource) -> AppState {
        AppState {
            engine: Some(engine),
            source: Arc::new(source),
            save_lock: Arc::default(),
        }
    }

    pub fn edit(source: ConfigSource) -> AppState {
        AppState {
            engine: None,
            source: Arc::new(source),
            save_lock: Arc::default(),
        }
    }

    fn engine(&self) -> Result<&Engine, StatusCode> {
        self.engine.as_ref().ok_or(StatusCode::NOT_FOUND)
    }
}

/// Starts the web UI the first time it's asked for, so a run can get a dashboard after the fact.
pub struct Launcher {
    state: AppState,
    port: u16,
    /// The port was asked for explicitly; don't fall back to a free one if it's taken.
    port_fixed: bool,
    url: Mutex<Option<String>>,
}

impl Launcher {
    pub fn new(state: AppState, port: u16, port_fixed: bool) -> Arc<Launcher> {
        Arc::new(Launcher {
            state,
            port,
            port_fixed,
            url: Mutex::new(None),
        })
    }

    /// The dashboard's URL, starting the server if it isn't running yet.
    pub async fn url(&self) -> Result<String> {
        let mut url = self.url.lock().await;
        if let Some(u) = &*url {
            return Ok(u.clone());
        }
        let started = match serve(self.state.clone(), self.port).await {
            Err(_) if !self.port_fixed => serve(self.state.clone(), 0).await?,
            other => other?,
        };
        *url = Some(started.clone());
        Ok(started)
    }
}

/// Opens `url` in the default browser, except in CI where there's nobody to look at it.
pub fn open_browser(url: &str) {
    if std::env::var_os("CI").is_some() {
        return;
    }
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Binds on localhost and serves in the background. Returns the base URL.
pub async fn serve(state: AppState, port: u16) -> Result<String> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("binding 127.0.0.1:{port} for the web UI (try --port)"))?;
    let addr = listener.local_addr()?;
    let app = router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(format!("http://{addr}"))
}

pub fn router(state: AppState) -> Router {
    Router::new()
        // Client-side routes (see assets/router.js): each serves its page, which reads the URL.
        .route("/", get(index))
        .route("/details", get(index))
        .route("/graph", get(index))
        .route("/resources", get(index))
        .route("/tasks/{*rest}", get(index))
        .route("/edit", get(editor))
        .route("/edit/{*rest}", get(editor))
        .route("/api/state", get(state_handler))
        .route("/api/logs", get(all_logs))
        .route("/api/metrics", get(metrics))
        .route("/api/tasks/{id}/logs", get(task_logs))
        .route("/api/tasks/{id}/debugger/{port}", get(debugger))
        .route("/api/tasks/{id}/debugger/{port}/open", get(open_debugger))
        .route("/api/tasks/{id}/{action}", post(task_action))
        .route("/api/shutdown", post(shutdown))
        .route("/api/events", get(events))
        .merge(config_api::routes())
        .fallback(static_asset)
        .layer(middleware::from_fn(local_only))
        .with_state(state)
}

/// Rejects requests that didn't come from a page served by us on this machine. The Host check
/// stops DNS rebinding; the Origin check stops other sites from POSTing to localhost (which
/// would otherwise let any web page stop tasks or write a config that runs commands).
async fn local_only(req: Request, next: Next) -> Response {
    if !is_local_request(req.method(), req.headers()) {
        return (StatusCode::FORBIDDEN, "forbidden: cross-origin request").into_response();
    }
    next.run(req).await
}

fn is_local_request(method: &Method, headers: &HeaderMap) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let hostname = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    if !matches!(hostname, "127.0.0.1" | "localhost" | "::1") {
        return false;
    }
    let mutating = !matches!(*method, Method::GET | Method::HEAD);
    if (mutating || headers.contains_key(header::UPGRADE))
        && let Some(origin) = headers.get(header::ORIGIN)
    {
        return origin.to_str().is_ok_and(|o| o == format!("http://{host}"));
    }
    true
}

async fn index(State(state): State<AppState>) -> Response {
    match state.engine {
        Some(_) => Html(INDEX_HTML).into_response(),
        None => Redirect::temporary("/edit").into_response(),
    }
}

async fn editor() -> Html<&'static str> {
    Html(EDITOR_HTML)
}

async fn static_asset(uri: Uri) -> Response {
    match ASSETS.iter().find(|(path, ..)| *path == uri.path()) {
        Some((_, content_type, body)) => (
            [
                (header::CONTENT_TYPE, *content_type),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            *body,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Serialize)]
struct StateResponse<'a> {
    plan: &'a Plan,
    statuses: Vec<TaskStatus>,
    run: RunStatus,
}

async fn state_handler(State(state): State<AppState>) -> Result<Response, StatusCode> {
    let view = state.engine()?.view();
    Ok(Json(StateResponse {
        plan: &view.plan,
        statuses: view.statuses,
        run: view.run,
    })
    .into_response())
}

async fn metrics(State(state): State<AppState>) -> Result<Json<History>, StatusCode> {
    Ok(Json(state.engine()?.metrics().history()))
}

#[derive(Deserialize)]
struct Tail {
    tail: Option<usize>,
}

#[derive(Deserialize)]
struct AllTail {
    tail: Option<usize>,
    /// Comma-separated task ids whose lines are left out, so the tail is filled with the rest.
    exclude: Option<String>,
}

async fn all_logs(
    State(state): State<AppState>,
    Query(q): Query<AllTail>,
) -> Result<Json<Vec<LogLine>>, StatusCode> {
    let engine = state.engine()?;
    let n = q.tail.unwrap_or(DEFAULT_TAIL);
    let exclude: Vec<usize> = q
        .exclude
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    if exclude.is_empty() {
        return Ok(Json(engine.logs().tail(None, n)));
    }
    let keep = |l: &LogLine| !exclude.contains(&l.task);
    Ok(Json(engine.logs().window(None, n, 0, &keep).0))
}

async fn task_logs(
    State(state): State<AppState>,
    Path(id): Path<usize>,
    Query(q): Query<Tail>,
) -> Result<Json<Vec<LogLine>>, StatusCode> {
    let engine = state.engine()?;
    if id >= engine.plan().tasks.len() {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(
        engine.logs().tail(Some(id), q.tail.unwrap_or(DEFAULT_TAIL)),
    ))
}

/// DevTools links for one of a task's debugger ports.
async fn devtools(state: &AppState, id: usize, port: u16) -> Result<DevTools, Response> {
    let engine = state.engine().map_err(IntoResponse::into_response)?;
    let ours = id < engine.plan().tasks.len()
        && engine
            .status(id)
            .ports
            .iter()
            .any(|p| p.number == port && p.debugger);
    if !ours {
        return Err((StatusCode::NOT_FOUND, format!("no debugger on :{port}")).into_response());
    }
    ports::devtools(port).await.ok_or_else(|| {
        let msg = format!("the debugger on :{port} has no target to inspect right now");
        (StatusCode::BAD_GATEWAY, msg).into_response()
    })
}

async fn debugger(
    State(state): State<AppState>,
    Path((id, port)): Path<(usize, u16)>,
) -> Result<Json<DevTools>, Response> {
    devtools(&state, id, port).await.map(Json)
}

/// A plain link target, so the dashboard can open DevTools in a new tab without a popup.
async fn open_debugger(
    State(state): State<AppState>,
    Path((id, port)): Path<(usize, u16)>,
) -> Response {
    match devtools(&state, id, port).await {
        Ok(d) => Redirect::temporary(&d.frontend).into_response(),
        Err(resp) => resp,
    }
}

async fn task_action(
    State(state): State<AppState>,
    Path((id, action)): Path<(usize, String)>,
) -> StatusCode {
    let Ok(engine) = state.engine() else {
        return StatusCode::NOT_FOUND;
    };
    if id >= engine.plan().tasks.len() {
        return StatusCode::NOT_FOUND;
    }
    let cmd = match action.as_str() {
        "start" => Command::Start(id),
        "stop" => Command::Stop(id),
        "restart" => Command::Restart(id),
        "restart-tree" => Command::RestartTree(id),
        "clear-logs" => {
            engine.logs().clear(Some(id));
            return StatusCode::ACCEPTED;
        }
        _ => return StatusCode::BAD_REQUEST,
    };
    engine.send(cmd);
    StatusCode::ACCEPTED
}

async fn shutdown(State(state): State<AppState>) -> StatusCode {
    match state.engine() {
        Ok(engine) => {
            engine.send(Command::Shutdown);
            StatusCode::ACCEPTED
        }
        Err(code) => code,
    }
}

async fn events(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    match state.engine {
        Some(engine) => ws.on_upgrade(move |socket| stream_events(socket, engine)),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Outbound {
    /// Sent on connect and whenever the client fell behind and missed events.
    Snapshot {
        statuses: Vec<TaskStatus>,
        run: RunStatus,
        resync: bool,
    },
    Metrics {
        #[serde(flatten)]
        sample: Sample,
    },
}

async fn stream_events(mut socket: WebSocket, engine: Engine) {
    let mut rx = engine.subscribe();
    let mut samples = engine.metrics().subscribe();
    let snapshot = |resync| {
        let view = engine.view();
        serde_json::to_string(&Outbound::Snapshot {
            statuses: view.statuses,
            run: view.run,
            resync,
        })
        .unwrap()
    };
    if socket
        .send(Message::Text(snapshot(false).into()))
        .await
        .is_err()
    {
        return;
    }
    loop {
        tokio::select! {
            ev = rx.recv() => {
                let text = match ev {
                    Ok(ev) => serde_json::to_string::<Event>(&ev).unwrap(),
                    Err(broadcast::error::RecvError::Lagged(_)) => snapshot(true),
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                if socket.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            sample = samples.recv() => {
                let sample = match sample {
                    Ok(sample) => sample,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let text = serde_json::to_string(&Outbound::Metrics { sample }).unwrap();
                if socket.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            msg = socket.recv() => match msg {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(cmd) = serde_json::from_str::<Command>(&t) {
                        engine.send(cmd);
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn local_only_rules() {
        let (get, post) = (Method::GET, Method::POST);
        let local = |m: &Method, extra: &[(&'static str, &str)]| {
            let mut pairs = vec![("host", "127.0.0.1:4545")];
            pairs.extend_from_slice(extra);
            is_local_request(m, &headers(&pairs))
        };
        assert!(is_local_request(
            &get,
            &headers(&[("host", "localhost:4545")])
        ));
        assert!(is_local_request(&get, &headers(&[("host", "[::1]:4545")])));
        assert!(!is_local_request(
            &get,
            &headers(&[("host", "evil.example:4545")])
        ));
        assert!(!is_local_request(&get, &headers(&[])));
        assert!(local(&get, &[("origin", "https://evil.example")]));
        assert!(local(&post, &[]));
        assert!(local(&post, &[("origin", "http://127.0.0.1:4545")]));
        assert!(!local(&post, &[("origin", "https://evil.example")]));
        assert!(!local(&post, &[("origin", "http://localhost:4545")]));
        assert!(!local(&post, &[("origin", "null")]));
        assert!(!local(
            &get,
            &[("upgrade", "websocket"), ("origin", "https://evil.example")]
        ));
    }
}
