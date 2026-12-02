//! Web dashboard: a small REST API, a WebSocket event stream, and an embedded single page.

use crate::engine::{Command, Engine, Event, RunStatus, TaskStatus};
use crate::logs::LogLine;
use crate::plan::Plan;
use anyhow::{Context, Result};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

const INDEX_HTML: &str = include_str!("assets/index.html");
const APP_JS: &str = include_str!("assets/app.js");
const APP_CSS: &str = include_str!("assets/app.css");
const DEFAULT_TAIL: usize = 2000;

/// Binds the dashboard on localhost and serves it in the background. Returns its URL.
pub async fn serve(engine: Engine, port: u16) -> Result<String> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("binding 127.0.0.1:{port} for the dashboard (try --port)"))?;
    let addr = listener.local_addr()?;
    let app = router(engine);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(format!("http://{addr}"))
}

pub fn router(engine: Engine) -> Router {
    Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .route(
            "/app.js",
            get(|| async { asset("text/javascript; charset=utf-8", APP_JS) }),
        )
        .route(
            "/app.css",
            get(|| async { asset("text/css; charset=utf-8", APP_CSS) }),
        )
        .route("/api/state", get(state))
        .route("/api/logs", get(all_logs))
        .route("/api/tasks/{id}/logs", get(task_logs))
        .route("/api/tasks/{id}/{action}", post(task_action))
        .route("/api/shutdown", post(shutdown))
        .route("/api/events", get(events))
        .with_state(engine)
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

#[derive(Serialize)]
struct StateResponse<'a> {
    plan: &'a Plan,
    statuses: Vec<TaskStatus>,
    run: RunStatus,
}

async fn state(State(engine): State<Engine>) -> Response {
    Json(StateResponse {
        plan: engine.plan(),
        statuses: engine.statuses(),
        run: engine.run_status(),
    })
    .into_response()
}

#[derive(Deserialize)]
struct Tail {
    tail: Option<usize>,
}

async fn all_logs(State(engine): State<Engine>, Query(q): Query<Tail>) -> Json<Vec<LogLine>> {
    Json(engine.logs().tail(None, q.tail.unwrap_or(DEFAULT_TAIL)))
}

async fn task_logs(
    State(engine): State<Engine>,
    Path(id): Path<usize>,
    Query(q): Query<Tail>,
) -> Result<Json<Vec<LogLine>>, StatusCode> {
    if id >= engine.plan().tasks.len() {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(
        engine.logs().tail(Some(id), q.tail.unwrap_or(DEFAULT_TAIL)),
    ))
}

async fn task_action(
    State(engine): State<Engine>,
    Path((id, action)): Path<(usize, String)>,
) -> StatusCode {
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

async fn shutdown(State(engine): State<Engine>) -> StatusCode {
    engine.send(Command::Shutdown);
    StatusCode::ACCEPTED
}

async fn events(ws: WebSocketUpgrade, State(engine): State<Engine>) -> Response {
    ws.on_upgrade(move |socket| stream_events(socket, engine))
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Hello {
    /// Sent on connect and whenever the client fell behind and missed events.
    Snapshot {
        statuses: Vec<TaskStatus>,
        run: RunStatus,
        resync: bool,
    },
}

async fn stream_events(mut socket: WebSocket, engine: Engine) {
    let mut rx = engine.subscribe();
    let snapshot = |resync| {
        serde_json::to_string(&Hello::Snapshot {
            statuses: engine.statuses(),
            run: engine.run_status(),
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
