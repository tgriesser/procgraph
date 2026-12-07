use procgraph::ui::plain;
use procgraph::{Config, Engine, Selection, TaskState, plan};
use std::time::Duration;

const YAML: &str = r#"
tasks:
  build: { cmd: "echo built" }
  test: { cmd: "echo tested", depends_on: build }
  broken: { cmd: "exit 3" }
targets:
  default:
    tasks: [test]
    ready_message: All good
  fail: [broken]
"#;

fn start(target: &str) -> (tempfile::TempDir, Engine) {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let cfg = Config::from_str(YAML, base.join("procgraph.yaml"), base).unwrap();
    let sel = Selection {
        names: vec![target.into()],
        ..Default::default()
    };
    let engine = Engine::start(plan::resolve(&cfg, &sel).unwrap()).unwrap();
    (dir, engine)
}

async fn until(engine: &Engine, pred: impl Fn(&Engine) -> bool) {
    let mut rx = engine.subscribe();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !pred(engine) {
            let _ = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
        }
    })
    .await
    .expect("timed out");
}

async fn plain(
    engine: Engine,
    rx: tokio::sync::broadcast::Receiver<procgraph::Event>,
) -> (i32, String) {
    let mut out = Vec::new();
    let code = tokio::time::timeout(
        Duration::from_secs(10),
        plain::run_to(engine, rx, None, &mut out, false),
    )
    .await
    .expect("plain output never finished")
    .unwrap();
    (code, String::from_utf8(out).unwrap())
}

#[tokio::test]
async fn catches_up_on_a_run_that_finished_before_it_subscribed() {
    let (_dir, engine) = start("default");
    until(&engine, |e| e.run_status().finished.is_some()).await;
    let rx = engine.subscribe();
    let (code, out) = plain(engine, rx).await;
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("build │ built\n"), "{out}");
    assert!(out.contains(" test │ tested\n"), "{out}");
    assert!(out.contains("✓ All good"), "{out}");

    let (_dir, engine) = start("fail");
    until(&engine, |e| e.run_status().finished.is_some()).await;
    let rx = engine.subscribe();
    assert_eq!(plain(engine, rx).await.0, 1);
}

#[tokio::test]
async fn lines_already_queued_print_once() {
    let (_dir, engine) = start("default");
    let rx = engine.subscribe();
    let build = engine.plan().task_by_name("build").unwrap().id;
    until(&engine, |e| e.status(build).state == TaskState::Succeeded).await;
    let (code, out) = plain(engine, rx).await;
    assert_eq!(code, 0, "{out}");
    for line in [
        "build │ $ echo built\n",
        "build │ built\n",
        " test │ tested\n",
    ] {
        assert_eq!(out.matches(line).count(), 1, "{line:?} in:\n{out}");
    }
}
