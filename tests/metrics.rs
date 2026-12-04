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

    assert!(history.cores >= 1);

    engine.send(Command::Shutdown);
    tokio::time::timeout(Duration::from_secs(10), engine.wait_stopped())
        .await
        .unwrap();
}

#[tokio::test]
async fn idle_after_a_burst_reads_zero() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    // Busy on shell builtins until `stop` exists, then idle; the trailing `true` keeps the
    // shell from exec-ing `sleep`, so the busy process itself is the one that goes idle.
    let yaml = r#"
tasks:
  burst: { kind: service, cmd: "while [ ! -e stop ]; do :; done; sleep 60; true" }
targets:
  default: [burst]
"#;
    let cfg = Config::from_str(yaml, base.join("procgraph.yaml"), base.clone()).unwrap();
    let engine = Engine::start(plan::resolve(&cfg, &Selection::default()).unwrap()).unwrap();
    let mut rx = engine.metrics().subscribe();
    let cpu = |s: &procgraph::metrics::Sample| s.tasks.get("burst").map(|u| u.cpu);

    tokio::time::timeout(Duration::from_secs(15), async {
        while !cpu(&rx.recv().await.unwrap()).is_some_and(|c| c > 50.0) {}
    })
    .await
    .expect("burst never got busy");
    std::fs::write(base.join("stop"), "").unwrap();
    // The interval it stopped in still has some CPU; once it's fully idle it must read 0
    // rather than holding on to that last nonzero value.
    tokio::time::timeout(Duration::from_secs(15), async {
        while cpu(&rx.recv().await.unwrap()) != Some(0.0) {}
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "idle task kept reporting CPU: {:?}",
            engine.metrics().history().latest("burst")
        )
    });

    engine.send(Command::Shutdown);
    tokio::time::timeout(Duration::from_secs(10), engine.wait_stopped())
        .await
        .unwrap();
}
