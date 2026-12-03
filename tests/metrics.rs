use procgraph::{Command, Config, Engine, Selection, plan};
use std::time::Duration;

#[tokio::test]
async fn usage_includes_child_processes() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let yaml = r#"
tasks:
  burn: { kind: service, cmd: "sh -c 'while :; do :; done' & while :; do :; done" }
  done: { cmd: "true" }
targets:
  default: [burn, done]
"#;
    let cfg = Config::from_str(yaml, base.join("procgraph.yaml"), base).unwrap();
    let engine = Engine::start(plan::resolve(&cfg, &Selection::default()).unwrap()).unwrap();

    // Two busy loops, the leader and its child: well over one core only if the child counts.
    let mut rx = engine.metrics().subscribe();
    let burn = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let sample = rx.recv().await.unwrap();
            if let Some(u) = sample.tasks.get("burn")
                && u.cpu > 130.0
            {
                break *u;
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "burn never exceeded one core: {:?}",
            engine.metrics().history().latest("burn")
        )
    });
    assert!(burn.rss > 0);

    let history = engine.metrics().history();
    assert_eq!(history.times.len(), history.tasks["burn"].len());
    assert!(!history.tasks.contains_key("done"));

    engine.send(Command::Shutdown);
    tokio::time::timeout(Duration::from_secs(10), engine.wait_stopped())
        .await
        .unwrap();
}
