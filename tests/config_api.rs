use procgraph::reload::ConfigSource;
use procgraph::ui::web::{AppState, serve};
use procgraph::{Command, Config, Engine, Selection, plan};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CONFIG: &str = r#"# The demo config.
tasks:
  # A database stand-in.
  db:
    kind: service
    cmd: echo db; sleep 60
  api:
    kind: service
    depends_on: db # needs the db
    cmd: echo "api v1"; sleep 60
targets:
  default: [api]
"#;

struct Http {
    addr: String,
    token: String,
}

impl Http {
    /// From the URL `serve` returns, which carries the access token.
    fn new(url: &str) -> Http {
        let rest = url.trim_start_matches("http://");
        let (addr, query) = rest.split_once('/').unwrap();
        let token = query.split_once("token=").unwrap().1;
        Http {
            addr: addr.into(),
            token: token.into(),
        }
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        headers: &[(&str, &str)],
    ) -> (u16, Value, String) {
        let mut s = tokio::net::TcpStream::connect(&self.addr).await.unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut req = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
            req.push_str(&format!("Host: {}\r\n", self.addr));
        }
        req.push_str(&format!("Authorization: Bearer {}\r\n", self.token));
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        s.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await.unwrap();
        let text = String::from_utf8_lossy(&buf).into_owned();
        let status = text[9..12].parse().unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        (
            status,
            serde_json::from_str(body).unwrap_or(Value::Null),
            head.to_string(),
        )
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let (s, v, _) = self.request("GET", path, None, &[]).await;
        (s, v)
    }

    async fn send(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let (s, v, _) = self.request(method, path, Some(&body), &[]).await;
        (s, v)
    }
}

fn source(path: &Path) -> ConfigSource {
    ConfigSource {
        path: path.to_path_buf(),
        selection: Selection::default(),
    }
}

async fn editor(path: &Path) -> Http {
    let url = serve(AppState::edit(source(path)), 0).await.unwrap();
    Http::new(&url)
}

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    (dir, base)
}

#[tokio::test]
async fn new_file_then_save_preserves_text_exactly() {
    let (_dir, base) = tmp();
    let path = base.join("procgraph.yaml");
    let http = editor(&path).await;

    let (code, cfg) = http.get("/api/config").await;
    assert_eq!(code, 200);
    assert_eq!(cfg["exists"], false);
    assert_eq!(cfg["version"], "absent");
    assert_eq!(cfg["live"], false);
    assert!(cfg["text"].as_str().unwrap().contains("tasks:"));

    // The starter template is itself valid.
    let (_, v) = http
        .send(
            "POST",
            "/api/config/validate",
            json!({ "text": cfg["text"] }),
        )
        .await;
    assert_eq!(v["ok"], true, "{v}");

    let (code, saved) = http
        .send(
            "PUT",
            "/api/config",
            json!({ "text": CONFIG, "base_version": "absent" }),
        )
        .await;
    assert_eq!(code, 200, "{saved}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), CONFIG);

    let (_, cfg) = http.get("/api/config").await;
    assert_eq!(cfg["exists"], true);
    assert_eq!(cfg["version"], saved["version"]);
    assert_eq!(cfg["text"], CONFIG);

    // Saving against the old version is a conflict that hands back the current text.
    let (code, conflict) = http
        .send(
            "PUT",
            "/api/config",
            json!({ "text": "tasks: {}\n", "base_version": "absent" }),
        )
        .await;
    assert_eq!(code, 409);
    assert_eq!(conflict["text"], CONFIG);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), CONFIG);

    // Invalid configs are refused unless forced.
    let bad = CONFIG.replace("depends_on: db", "depends_on: nope");
    let (code, res) = http
        .send(
            "PUT",
            "/api/config",
            json!({ "text": bad, "base_version": saved["version"] }),
        )
        .await;
    assert_eq!(code, 422);
    assert_eq!(res["errors"][0]["task"], "api");
    let (code, _) = http
        .send(
            "PUT",
            "/api/config",
            json!({ "text": bad, "base_version": saved["version"], "force": true }),
        )
        .await;
    assert_eq!(code, 200);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
}

#[tokio::test]
async fn validation_reports_positions_tasks_and_a_preview() {
    let (_dir, base) = tmp();
    let http = editor(&base.join("procgraph.yaml")).await;
    let validate = |text: &str| {
        let body = json!({ "text": text });
        let http = &http;
        async move { http.send("POST", "/api/config/validate", body).await.1 }
    };

    let v = validate("tasks:\n  a:\n    cmd: [unclosed\n").await;
    assert_eq!(v["ok"], false);
    assert!(v["errors"][0]["line"].as_u64().unwrap() >= 3, "{v}");

    let v = validate("tasks:\n  a:\n    cmd: echo\n    bogus: 1\n").await;
    let e = &v["errors"][0];
    assert!(e["message"].as_str().unwrap().contains("bogus"), "{v}");
    assert_eq!(e["line"], 4, "{v}");

    let v = validate(
        "tasks:\n  build:\n    matrix: { pkg: [a, b] }\n    cmd: echo $pkg\n    depends_on: missing\n",
    )
    .await;
    assert_eq!(v["errors"][0]["task"], "build", "{v}");

    let v = validate(CONFIG).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["targets"], json!(["default"]));
    assert_eq!(v["tasks"], 2);
    let names: Vec<&str> = v["plan"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["db", "api"]);

    let v = http
        .send(
            "POST",
            "/api/config/validate",
            json!({ "text": CONFIG, "target": "db" }),
        )
        .await
        .1;
    assert_eq!(v["plan"]["tasks"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn cross_origin_requests_are_refused() {
    let (_dir, base) = tmp();
    let path = base.join("procgraph.yaml");
    let http = editor(&path).await;
    let body = json!({ "text": CONFIG, "base_version": "absent" });

    let (code, _, _) = http
        .request(
            "PUT",
            "/api/config",
            Some(&body),
            &[("Origin", "https://evil.example")],
        )
        .await;
    assert_eq!(code, 403);
    let (code, _, _) = http
        .request("GET", "/api/config", None, &[("Host", "evil.example")])
        .await;
    assert_eq!(code, 403);
    assert!(!path.exists());

    let origin = format!("http://{}", http.addr);
    let (code, _, _) = http
        .request("PUT", "/api/config", Some(&body), &[("Origin", &origin)])
        .await;
    assert_eq!(code, 200);

    // Without a run attached, the dashboard isn't there and `/` goes to the editor.
    assert_eq!(http.get("/api/state").await.0, 404);
    let (code, _, head) = http.request("GET", "/", None, &[]).await;
    assert_eq!(code, 307);
    assert!(head.to_lowercase().contains("location: /edit"), "{head}");
    let (code, _, head) = http.request("GET", "/tasks/api/graph", None, &[]).await;
    assert_eq!(code, 307);
    assert!(head.to_lowercase().contains("location: /edit"), "{head}");
    assert_eq!(http.get("/edit").await.0, 200);
    assert_eq!(http.get("/vendor/yaml.mjs").await.0, 200);
    assert_eq!(http.get("/highlight.js").await.0, 200);
}

#[tokio::test]
async fn save_and_apply_reloads_the_run() {
    let (_dir, base) = tmp();
    let path = base.join("procgraph.yaml");
    std::fs::write(&path, CONFIG).unwrap();
    let cfg = Config::load(&path).unwrap();
    let engine = Engine::start(plan::resolve(&cfg, &Selection::default()).unwrap()).unwrap();
    let url = serve(AppState::run(engine.clone(), source(&path)), 0)
        .await
        .unwrap();
    let http = Http::new(&url);

    let (_, current) = http.get("/api/config").await;
    assert_eq!(current["live"], true);
    let next = CONFIG.replace("api v1", "api v2");
    let (code, res) = http
        .send(
            "PUT",
            "/api/config",
            json!({ "text": next, "base_version": current["version"], "apply": true }),
        )
        .await;
    assert_eq!(code, 200, "{res}");
    assert_eq!(res["applied"]["changed"], json!(["api"]), "{res}");
    assert!(
        engine
            .plan()
            .task_by_name("api")
            .unwrap()
            .cmd
            .contains("api v2")
    );

    // Editing the file by hand and reloading also works.
    std::fs::write(&path, CONFIG).unwrap();
    let (code, res) = http.send("POST", "/api/reload", json!({})).await;
    assert_eq!(code, 200, "{res}");
    assert_eq!(res["changed"], json!(["api"]));

    std::fs::write(&path, "tasks: [").unwrap();
    let (code, res) = http.send("POST", "/api/reload", json!({})).await;
    assert_eq!(code, 422);
    assert!(res["error"].as_str().unwrap().contains("parsing"), "{res}");

    engine.send(Command::Shutdown);
    tokio::time::timeout(Duration::from_secs(10), engine.wait_stopped())
        .await
        .unwrap();
}

#[tokio::test]
async fn launcher_starts_the_server_once_and_falls_back_to_a_free_port() {
    use procgraph::ui::web::Launcher;
    let (_dir, base) = tmp();
    let path = base.join("procgraph.yaml");
    // Hold a port so the launcher's preferred one is taken.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = taken.local_addr().unwrap().port();

    let launcher = Launcher::new(AppState::edit(source(&path)), busy, false);
    let url = launcher.url().await.unwrap();
    assert!(!url.contains(&format!(":{busy}/")), "{url}");
    assert!(url.contains("/edit?token="), "{url}");
    assert_eq!(launcher.url().await.unwrap(), url, "started once");
    let http = Http::new(&url);
    assert_eq!(http.get("/api/config").await.0, 200);

    let fixed = Launcher::new(AppState::edit(source(&path)), busy, true);
    assert!(
        fixed.url().await.is_err(),
        "an explicit --port must not move"
    );
}
