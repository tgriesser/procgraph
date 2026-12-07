use futures::{SinkExt, StreamExt};
use procgraph::{Command, Config, Engine, Selection, plan};
use serde_json::Value;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const YAML: &str = r#"
tasks:
  api:
    kind: service
    ready_on: listening
    cmd: echo "warming up" >&2; echo "listening on :3000"; sleep 60
  seed: { cmd: echo seeded }
targets:
  default: [api, seed]
"#;

/// The address and access token from the URL `serve` returns.
struct Server {
    addr: String,
    token: String,
}

impl Server {
    fn new(url: &str) -> Server {
        let (addr, token) = url
            .trim_start_matches("http://")
            .split_once("/?token=")
            .unwrap();
        Server {
            addr: addr.into(),
            token: token.into(),
        }
    }
}

/// Minimal HTTP/1.1 client so the tests don't need an HTTP client crate.
async fn http(srv: &Server, method: &str, path: &str) -> (u16, String) {
    let auth = format!("Authorization: Bearer {}\r\n", srv.token);
    let (status, _, body) = raw(srv, method, path, &auth).await;
    (status, body)
}

/// Sends `headers` (each ending in CRLF); returns the status, head and body.
async fn raw(srv: &Server, method: &str, path: &str, headers: &str) -> (u16, String, String) {
    let addr = &srv.addr;
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{headers}Content-Length: 0\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text[9..12].parse().unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    (status, head.to_lowercase(), body.to_string())
}

async fn next_json(
    ws: &mut (impl StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin),
) -> Value {
    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Text(t) => return serde_json::from_str(&t).unwrap(),
            _ => continue,
        }
    }
}

async fn start(dir: &tempfile::TempDir) -> (Engine, Server) {
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let cfg = Config::from_str(YAML, base.join("procgraph.yaml"), base).unwrap();
    let engine = Engine::start(plan::resolve(&cfg, &Selection::default()).unwrap()).unwrap();
    let source = procgraph::reload::ConfigSource {
        path: cfg.path.clone(),
        selection: Selection::default(),
    };
    let state = procgraph::ui::web::AppState::run(engine.clone(), source);
    let url = procgraph::ui::web::serve(state, 0).await.unwrap();
    (engine, Server::new(&url))
}

#[tokio::test]
async fn the_access_token_is_required() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = start(&dir).await;
    let port = srv.addr.rsplit_once(':').unwrap().1;

    for (method, path) in [
        ("GET", "/"),
        ("GET", "/app.js"),
        ("GET", "/api/state"),
        ("GET", "/api/config"),
        ("POST", "/api/tasks/0/stop"),
        ("POST", "/api/shutdown"),
    ] {
        assert_eq!(raw(&srv, method, path, "").await.0, 401, "{method} {path}");
    }
    let (code, _, html) = raw(&srv, "GET", "/tasks/api", "").await;
    assert_eq!(code, 401);
    assert!(html.contains("?token="), "{html}");
    let err = tokio_tungstenite::connect_async(format!("ws://{}/api/events", srv.addr))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("401"), "{err}");

    // The printed link swaps the token for a cookie and drops it from the URL.
    assert_eq!(raw(&srv, "GET", "/?token=0000", "").await.0, 401);
    let path = format!("/tasks/api?view=x&token={}", srv.token);
    let (code, head, _) = raw(&srv, "GET", &path, "").await;
    assert_eq!(code, 303);
    assert!(
        head.contains("\r\nlocation: /tasks/api?view=x\r\n"),
        "{head}"
    );
    let cookie = format!("procgraph_{port}={}", srv.token);
    assert!(
        head.contains(&format!(
            "set-cookie: {cookie}; httponly; samesite=strict; path=/"
        )),
        "{head}"
    );
    let (_, head, _) = raw(
        &srv,
        "GET",
        &format!("//evil.example?token={}", srv.token),
        "",
    )
    .await;
    assert!(head.contains("\r\nlocation: /evil.example\r\n"), "{head}");

    let with = |c: &str| format!("Cookie: {c}\r\n");
    assert_eq!(raw(&srv, "GET", "/api/state", &with(&cookie)).await.0, 200);
    let other_port = format!("procgraph_1={}", srv.token);
    assert_eq!(
        raw(&srv, "GET", "/api/state", &with(&other_port)).await.0,
        401
    );

    engine.send(Command::Shutdown);
    tokio::time::timeout(Duration::from_secs(10), engine.wait_stopped())
        .await
        .unwrap();
}

#[tokio::test]
async fn rest_and_websocket() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = start(&dir).await;
    let api = engine.plan().task_by_name("api").unwrap().id;

    let (code, html) = http(&srv, "GET", "/").await;
    assert_eq!(code, 200);
    assert!(html.contains("<title>procgraph</title>"));
    assert_eq!(http(&srv, "GET", "/app.js").await.0, 200);
    assert_eq!(http(&srv, "GET", "/app.css").await.0, 200);
    assert_eq!(http(&srv, "GET", "/router.js").await.0, 200);
    assert_eq!(http(&srv, "GET", "/offline.js").await.0, 200);
    for path in [
        "/graph",
        "/resources",
        "/tasks/api",
        "/tasks/a%2Fb%3Ac/details",
    ] {
        let (code, html) = http(&srv, "GET", path).await;
        assert_eq!(code, 200, "{path}");
        assert!(html.contains("<title>procgraph</title>"), "{path}");
    }
    for path in ["/edit", "/edit/tasks/api?view=yaml", "/edit/settings"] {
        let (code, html) = http(&srv, "GET", path).await;
        assert_eq!(code, 200, "{path}");
        assert!(html.contains("<title>procgraph config</title>"), "{path}");
    }
    assert_eq!(http(&srv, "GET", "/nope").await.0, 404);

    let mut req = format!("ws://{}/api/events", srv.addr)
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "authorization",
        format!("Bearer {}", srv.token).parse().unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "snapshot");

    // Wait for the api to become ready via the event stream (unless it already was).
    if hello["statuses"][api]["state"] != "ready" {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let ev = next_json(&mut ws).await;
                if ev["type"] == "task" && ev["id"] == api && ev["status"]["state"] == "ready" {
                    break;
                }
            }
        })
        .await
        .expect("api never became ready");
    }

    let (code, body) = http(&srv, "GET", "/api/state").await;
    assert_eq!(code, 200);
    let state: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(state["plan"]["tasks"][api]["name"], "api");
    assert_eq!(state["statuses"][api]["state"], "ready");
    assert!(state["run"]["started_at"].as_u64() > Some(0), "{state}");

    // The socket streams a usage sample per second, and /api/metrics has the history.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let ev = next_json(&mut ws).await;
            if ev["type"] == "metrics" && ev["tasks"]["api"]["rss"].as_u64() > Some(0) {
                break;
            }
        }
    })
    .await
    .expect("no metrics sample for api");
    let (code, body) = http(&srv, "GET", "/api/metrics").await;
    assert_eq!(code, 200);
    let history: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(history["interval_ms"], 1000);
    assert_eq!(
        history["times"].as_array().unwrap().len(),
        history["tasks"]["api"].as_array().unwrap().len()
    );

    let (code, body) = http(&srv, "GET", &format!("/api/tasks/{api}/logs?tail=50")).await;
    assert_eq!(code, 200);
    assert!(body.contains("listening on :3000"), "{body}");
    assert_eq!(http(&srv, "GET", "/api/tasks/99/logs").await.0, 404);

    // ?stream= keeps only that stream's lines.
    let stream_lines = async |path: String| -> Vec<Value> {
        let (code, body) = http(&srv, "GET", &path).await;
        assert_eq!(code, 200, "{path}: {body}");
        serde_json::from_str(&body).unwrap()
    };
    let has = |lines: &[Value], text: &str| lines.iter().any(|l| l["text"] == text);
    let lines = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let lines = stream_lines(format!("/api/tasks/{api}/logs?stream=stderr")).await;
            if has(&lines, "warming up") {
                break lines;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("stderr line never arrived");
    assert!(lines.iter().all(|l| l["stream"] == "stderr"), "{lines:?}");
    // ?reach= extends a short tail back to that line, with context before it.
    let warming = lines.iter().find(|l| l["text"] == "warming up").unwrap()["seq"].clone();
    let lines = stream_lines(format!("/api/tasks/{api}/logs?tail=1")).await;
    assert!(!has(&lines, "warming up"));
    let lines = stream_lines(format!("/api/tasks/{api}/logs?tail=1&reach={warming}")).await;
    assert!(has(&lines, "warming up") && has(&lines, "listening on :3000"));
    assert_eq!(
        lines[0]["stream"], "system",
        "context before the line: {lines:?}"
    );
    let lines = stream_lines(format!("/api/tasks/{api}/logs?stream=stdout")).await;
    assert!(has(&lines, "listening on :3000") && !has(&lines, "warming up"));
    let lines = stream_lines("/api/logs?stream=stderr".into()).await;
    assert!(has(&lines, "warming up") && !has(&lines, "seeded"));
    assert_eq!(http(&srv, "GET", "/api/logs?stream=bogus").await.0, 400);

    let (_, body) = http(&srv, "GET", "/api/logs?tail=50").await;
    assert!(body.contains("listening on :3000"), "{body}");
    let (code, body) = http(&srv, "GET", &format!("/api/logs?tail=50&exclude={api}")).await;
    assert_eq!(code, 200);
    let lines: Value = serde_json::from_str(&body).unwrap();
    let lines = lines.as_array().unwrap();
    assert!(!lines.is_empty(), "other tasks' lines are still returned");
    assert!(lines.iter().all(|l| l["task"] != api), "{body}");
    assert_eq!(
        http(&srv, "POST", &format!("/api/tasks/{api}/bogus"))
            .await
            .0,
        400
    );

    // Restart over REST: the stream shows it stopping and becoming ready again on run 2.
    assert_eq!(
        http(&srv, "POST", &format!("/api/tasks/{api}/restart"))
            .await
            .0,
        202
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut saw_stopping = false;
        loop {
            let ev = next_json(&mut ws).await;
            if ev["type"] != "task" || ev["id"] != api {
                continue;
            }
            match ev["status"]["state"].as_str().unwrap() {
                "stopping" => saw_stopping = true,
                "ready" if saw_stopping => {
                    assert_eq!(ev["status"]["runs"], 2);
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("restart not observed");

    // Commands can also be sent over the socket.
    let cmd = serde_json::to_string(&Command::Stop(api)).unwrap();
    ws.send(Message::Text(cmd.into())).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let ev = next_json(&mut ws).await;
            if ev["type"] == "task" && ev["id"] == api && ev["status"]["state"] == "stopped" {
                break;
            }
        }
    })
    .await
    .expect("stop over websocket not observed");

    assert_eq!(http(&srv, "POST", "/api/shutdown").await.0, 202);
    tokio::time::timeout(Duration::from_secs(10), engine.wait_stopped())
        .await
        .unwrap();
}
