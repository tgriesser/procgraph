use futures::{SinkExt, StreamExt};
use procgraph::{Command, Config, Engine, Selection, plan};
use serde_json::Value;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

const YAML: &str = r#"
tasks:
  api:
    kind: service
    ready_on: listening
    cmd: echo "listening on :3000"; sleep 60
  seed: { cmd: echo seeded }
targets:
  default: [api, seed]
"#;

/// Minimal HTTP/1.1 client so the tests don't need an HTTP client crate.
async fn http(addr: &str, method: &str, path: &str) -> (u16, String) {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text[9..12].parse().unwrap();
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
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

#[tokio::test]
async fn rest_and_websocket() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let cfg = Config::from_str(YAML, base.join("procgraph.yaml"), base).unwrap();
    let engine = Engine::start(plan::resolve(&cfg, &Selection::default()).unwrap()).unwrap();
    let source = procgraph::reload::ConfigSource {
        path: cfg.path.clone(),
        selection: Selection::default(),
    };
    let state = procgraph::ui::web::AppState::run(engine.clone(), source);
    let url = procgraph::ui::web::serve(state, 0).await.unwrap();
    let addr = url.trim_start_matches("http://").to_string();
    let api = engine.plan().task_by_name("api").unwrap().id;

    let (code, html) = http(&addr, "GET", "/").await;
    assert_eq!(code, 200);
    assert!(html.contains("<title>procgraph</title>"));
    assert_eq!(http(&addr, "GET", "/app.js").await.0, 200);
    assert_eq!(http(&addr, "GET", "/app.css").await.0, 200);
    assert_eq!(http(&addr, "GET", "/router.js").await.0, 200);
    for path in ["/graph", "/resources", "/tasks/api", "/tasks/a%2Fb%3Ac/details"] {
        let (code, html) = http(&addr, "GET", path).await;
        assert_eq!(code, 200, "{path}");
        assert!(html.contains("<title>procgraph</title>"), "{path}");
    }
    for path in ["/edit", "/edit/tasks/api?view=yaml", "/edit/settings"] {
        let (code, html) = http(&addr, "GET", path).await;
        assert_eq!(code, 200, "{path}");
        assert!(html.contains("<title>procgraph config</title>"), "{path}");
    }
    assert_eq!(http(&addr, "GET", "/nope").await.0, 404);

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/events"))
        .await
        .unwrap();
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

    let (code, body) = http(&addr, "GET", "/api/state").await;
    assert_eq!(code, 200);
    let state: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(state["plan"]["tasks"][api]["name"], "api");
    assert_eq!(state["statuses"][api]["state"], "ready");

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
    let (code, body) = http(&addr, "GET", "/api/metrics").await;
    assert_eq!(code, 200);
    let history: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(history["interval_ms"], 1000);
    assert_eq!(
        history["times"].as_array().unwrap().len(),
        history["tasks"]["api"].as_array().unwrap().len()
    );

    let (code, body) = http(&addr, "GET", &format!("/api/tasks/{api}/logs?tail=50")).await;
    assert_eq!(code, 200);
    assert!(body.contains("listening on :3000"), "{body}");
    assert_eq!(http(&addr, "GET", "/api/tasks/99/logs").await.0, 404);

    let (_, body) = http(&addr, "GET", "/api/logs?tail=50").await;
    assert!(body.contains("listening on :3000"), "{body}");
    let (code, body) = http(&addr, "GET", &format!("/api/logs?tail=50&exclude={api}")).await;
    assert_eq!(code, 200);
    let lines: Value = serde_json::from_str(&body).unwrap();
    let lines = lines.as_array().unwrap();
    assert!(!lines.is_empty(), "other tasks' lines are still returned");
    assert!(lines.iter().all(|l| l["task"] != api), "{body}");
    assert_eq!(
        http(&addr, "POST", &format!("/api/tasks/{api}/bogus"))
            .await
            .0,
        400
    );

    // Restart over REST: the stream shows it stopping and becoming ready again on run 2.
    assert_eq!(
        http(&addr, "POST", &format!("/api/tasks/{api}/restart"))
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

    assert_eq!(http(&addr, "POST", "/api/shutdown").await.0, 202);
    tokio::time::timeout(Duration::from_secs(10), engine.wait_stopped())
        .await
        .unwrap();
}
