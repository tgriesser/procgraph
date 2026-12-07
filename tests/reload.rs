use procgraph::{Command, Config, Engine, Selection, TaskState, plan};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Run {
    engine: Engine,
    base: PathBuf,
    _dir: tempfile::TempDir,
}

impl Run {
    fn new(yaml: &str) -> Run {
        Run::with_dirs(yaml, &[])
    }

    fn with_dirs(yaml: &str, dirs: &[&str]) -> Run {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        for d in dirs {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        let engine = Engine::start(resolve(&base, yaml)).unwrap();
        Run {
            engine,
            base,
            _dir: dir,
        }
    }

    async fn reload(&self, yaml: &str) -> procgraph::ReloadSummary {
        self.engine.reload(resolve(&self.base, yaml)).await.unwrap()
    }

    fn id(&self, name: &str) -> Option<usize> {
        self.engine.plan().task_by_name(name).map(|t| t.id)
    }

    fn state(&self, name: &str) -> Option<TaskState> {
        let view = self.engine.view();
        let id = view.plan.task_by_name(name)?.id;
        Some(view.statuses[id].state)
    }

    fn pid(&self, name: &str) -> Option<u32> {
        let view = self.engine.view();
        let id = view.plan.task_by_name(name)?.id;
        view.statuses[id].pid
    }

    fn logs(&self, name: &str) -> String {
        let Some(id) = self.id(name) else {
            return String::new();
        };
        self.engine
            .logs()
            .tail(Some(id), 1000)
            .iter()
            .map(|l| l.text.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn until(&self, what: &str, secs: u64, pred: impl Fn(&Run) -> bool) {
        let mut rx = self.engine.subscribe();
        let ok = tokio::time::timeout(Duration::from_secs(secs), async {
            while !pred(self) {
                let _ = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
            }
        })
        .await;
        if ok.is_err() {
            let view = self.engine.view();
            let states: Vec<String> = view
                .plan
                .tasks
                .iter()
                .map(|t| format!("{}={:?}", t.name, view.statuses[t.id]))
                .collect();
            panic!("timed out waiting for {what}:\n{}", states.join("\n"));
        }
    }

    async fn shutdown(&self) {
        self.engine.send(Command::Shutdown);
        tokio::time::timeout(Duration::from_secs(15), self.engine.wait_stopped())
            .await
            .expect("shutdown hung");
    }
}

fn resolve(base: &Path, yaml: &str) -> procgraph::Plan {
    let cfg = Config::from_str(yaml, base.join("procgraph.yaml"), base.to_path_buf()).unwrap();
    plan::resolve(&cfg, &Selection::default()).unwrap()
}

fn alive(pid: u32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None).is_ok()
}

async fn gone(pid: u32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

const BEFORE: &str = r#"
tasks:
  db:
    kind: service
    ready_on: db up
    cmd: echo "db up"; sleep 60
  api:
    kind: service
    ready_on: api v1
    depends_on: db
    cmd: echo "api v1"; sleep 60
  legacy:
    kind: service
    cmd: trap 'echo "legacy got TERM"; exit 0' TERM; echo legacy up; while true; do sleep 0.1; done
targets:
  default: [api, legacy]
"#;

const AFTER: &str = r#"
tasks:
  cache:
    kind: service
    ready_on: cache up
    cmd: echo "cache up"; sleep 60
  db:
    kind: service
    ready_on: db up
    cmd: echo "db up"; sleep 60
  api:
    kind: service
    ready_on: api v2
    depends_on: [db, cache]
    cmd: echo "api v2"; sleep 60
targets:
  default: [api]
"#;

#[tokio::test]
async fn unchanged_tasks_survive_and_others_are_updated() {
    let r = Run::new(BEFORE);
    r.until("everything ready", 10, |r| {
        r.state("api") == Some(TaskState::Ready) && r.logs("legacy").contains("legacy up")
    })
    .await;
    let db_pid = r.pid("db").unwrap();
    let api_pid = r.pid("api").unwrap();
    let legacy_pid = r.pid("legacy").unwrap();

    let summary = r.reload(AFTER).await;
    assert_eq!(summary.added, ["cache"]);
    assert_eq!(summary.removed, ["legacy"]);
    assert_eq!(summary.changed, ["api"]);
    assert_eq!(summary.generation, 1);
    assert!(r.id("legacy").is_none());

    r.until("api restarted with the new command", 10, |r| {
        r.state("api") == Some(TaskState::Ready) && r.logs("api").contains("api v2")
    })
    .await;
    assert_eq!(r.state("cache"), Some(TaskState::Ready));
    assert_ne!(r.pid("api"), Some(api_pid));
    assert!(gone(api_pid).await, "old api process still running");

    // db kept its process and its scrollback, under its new id.
    assert_eq!(r.pid("db"), Some(db_pid));
    assert!(r.logs("db").contains("db up"));
    assert!(
        r.logs("api").contains("api v1"),
        "api scrollback should survive"
    );
    assert!(r.logs("api").contains("definition changed; restarting"));

    // The removed task was stopped; its late output (from the TERM trap) went nowhere.
    assert!(gone(legacy_pid).await, "removed task still running");
    for name in ["db", "api", "cache"] {
        assert!(!r.logs(name).contains("legacy"), "{name}: {}", r.logs(name));
    }
    r.shutdown().await;
}

#[tokio::test]
async fn reload_restarts_only_on_meaningful_changes() {
    let yaml = |desc: &str, cmd: &str| {
        format!(
            "tasks:\n  svc:\n    kind: service\n    description: {desc}\n    cmd: {cmd}\n  once: {{ cmd: echo once }}\ntargets:\n  default: [svc, once]\n"
        )
    };
    let r = Run::new(&yaml("first", "echo up; sleep 60"));
    r.until("running", 10, |r| {
        r.state("svc") == Some(TaskState::Ready) && r.state("once") == Some(TaskState::Succeeded)
    })
    .await;
    let pid = r.pid("svc").unwrap();

    let s = r.reload(&yaml("second", "echo up; sleep 60")).await;
    assert!(s.changed.is_empty(), "{s:?}");
    assert_eq!(r.pid("svc"), Some(pid));
    assert_eq!(
        r.engine.plan().tasks[r.id("svc").unwrap()]
            .description
            .as_deref(),
        Some("second")
    );
    // A finished oneshot that didn't change isn't re-run.
    assert_eq!(r.state("once"), Some(TaskState::Succeeded));
    assert_eq!(r.engine.status(r.id("once").unwrap()).runs, 1);

    // A stopped task stays stopped even when its definition changes.
    r.engine.send(Command::Stop(r.id("svc").unwrap()));
    r.until("stopped", 10, |r| {
        r.state("svc") == Some(TaskState::Stopped)
    })
    .await;
    let s = r.reload(&yaml("second", "echo changed; sleep 60")).await;
    assert_eq!(s.changed, ["svc"]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.state("svc"), Some(TaskState::Stopped));
    assert_eq!(r.pid("svc"), None);

    r.engine.send(Command::Start(r.id("svc").unwrap()));
    r.until("started with the new command", 10, |r| {
        r.state("svc") == Some(TaskState::Ready) && r.logs("svc").contains("\nchanged")
    })
    .await;
    r.shutdown().await;
}

#[tokio::test]
async fn reload_updates_watch_paths() {
    let yaml = |dir: &str| {
        format!(
            "tasks:\n  build:\n    cmd: echo built\n    watch: {dir}\ntargets:\n  default: [build]\n"
        )
    };
    let r = Run::with_dirs(&yaml("a"), &["a", "b"]);
    let runs = |r: &Run| r.engine.status(r.id("build").unwrap()).runs;
    // macOS can report events from just before a watch starts, so let things settle and
    // compare run counts rather than expecting exact totals.
    let settle = || tokio::time::sleep(Duration::from_millis(1200));
    r.until("first build", 10, |r| {
        r.state("build") == Some(TaskState::Succeeded)
    })
    .await;
    settle().await;

    let before = runs(&r);
    let s = r.reload(&yaml("b")).await;
    assert_eq!(s.changed, ["build"]);
    r.until("rebuilt after the change", 10, |r| {
        runs(r) > before && r.state("build") == Some(TaskState::Succeeded)
    })
    .await;
    settle().await;

    let before = runs(&r);
    std::fs::write(r.base.join("a/x.txt"), "x").unwrap();
    settle().await;
    assert_eq!(runs(&r), before, "old path still watched");

    std::fs::write(r.base.join("b/x.txt"), "x").unwrap();
    r.until("rebuild from the new path", 10, |r| runs(r) > before)
        .await;
    r.shutdown().await;
}

#[tokio::test]
async fn shutdown_waits_for_removed_tasks() {
    let r = Run::new(
        r#"
tasks:
  keep: { kind: service, cmd: sleep 60 }
  slow:
    kind: service
    ready_on: up
    cmd: trap 'sleep 0.7; exit 0' TERM; echo up; while true; do sleep 0.1; done
targets:
  default: [keep, slow]
"#,
    );
    r.until("slow ready", 10, |r| {
        r.state("slow") == Some(TaskState::Ready)
    })
    .await;
    let pid = r.pid("slow").unwrap();
    let s = r
        .reload("tasks:\n  keep: { kind: service, cmd: sleep 60 }\ntargets:\n  default: [keep]\n")
        .await;
    assert_eq!(s.removed, ["slow"]);
    let started = Instant::now();
    r.shutdown().await;
    assert!(
        started.elapsed() >= Duration::from_millis(500),
        "shutdown didn't wait for the orphan"
    );
    assert!(gone(pid).await);
}

#[tokio::test]
async fn reload_skips_tasks_whose_when_no_longer_holds() {
    let yaml = |when: &str| {
        format!(
            "tasks:\n  once: {{ cmd: echo once{when} }}\n  svc: {{ kind: service, cmd: sleep 60{when} }}\ntargets:\n  default: [once, svc]\n"
        )
    };
    let r = Run::new(&yaml(""));
    r.until("running", 10, |r| {
        r.state("once") == Some(TaskState::Succeeded) && r.state("svc") == Some(TaskState::Ready)
    })
    .await;
    let pid = r.pid("svc").unwrap();

    let s = r.reload(&yaml(", when: { file_exists: missing }")).await;
    assert_eq!(s.changed, ["once", "svc"]);
    // The finished oneshot is skipped right away; the service once its process has stopped.
    assert_eq!(r.state("once"), Some(TaskState::Skipped));
    r.until("svc skipped", 10, |r| {
        r.state("svc") == Some(TaskState::Skipped)
    })
    .await;
    assert!(gone(pid).await, "skipped service still running");
    for name in ["once", "svc"] {
        let msg = r.engine.status(r.id(name).unwrap()).message.unwrap();
        assert!(msg.ends_with("missing does not exist"), "{name}: {msg}");
    }
    assert_eq!(r.engine.status(r.id("once").unwrap()).runs, 1);
    assert_eq!(r.engine.status(r.id("svc").unwrap()).runs, 1);
    r.until("finished", 10, |r| r.engine.run_status().finished.is_some())
        .await;
    assert_eq!(r.engine.run_status().finished, Some(true));
    r.shutdown().await;
}

#[tokio::test]
async fn reload_kills_removed_tasks_that_ignore_sigterm() {
    let r = Run::new(
        r#"
tasks:
  keep: { kind: service, cmd: sleep 60 }
  stubborn:
    kind: service
    ready_on: ^up$
    stop_timeout: 300ms
    cmd: trap '' TERM; echo up; while true; do sleep 0.05; done
targets:
  default: [keep, stubborn]
"#,
    );
    r.until("stubborn ready", 10, |r| {
        r.state("stubborn") == Some(TaskState::Ready)
    })
    .await;
    let pid = r.pid("stubborn").unwrap();
    let s = r
        .reload("tasks:\n  keep: { kind: service, cmd: sleep 60 }\ntargets:\n  default: [keep]\n")
        .await;
    assert_eq!(s.removed, ["stubborn"]);
    assert!(gone(pid).await, "removed task survived its stop_timeout");
    // Its exit was tracked, so shutdown has nothing left to wait for.
    let started = Instant::now();
    r.shutdown().await;
    assert!(started.elapsed() < Duration::from_secs(2));
}
