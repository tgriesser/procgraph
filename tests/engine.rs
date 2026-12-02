use procgraph::{Command, Config, Engine, Selection, TaskState, plan};
use std::path::Path;
use std::time::Duration;

struct Run {
    engine: Engine,
    dir: tempfile::TempDir,
}

impl Run {
    fn new(yaml: &str, names: &[&str]) -> Run {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let cfg = Config::from_str(yaml, base.join("procgraph.yaml"), base).unwrap();
        let sel = Selection {
            names: names.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        let engine = Engine::start(plan::resolve(&cfg, &sel).unwrap()).unwrap();
        Run { engine, dir }
    }

    fn id(&self, name: &str) -> usize {
        self.engine.plan().task_by_name(name).unwrap().id
    }

    fn state(&self, name: &str) -> TaskState {
        self.engine.status(self.id(name)).state
    }

    fn path(&self, p: &str) -> std::path::PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap().join(p)
    }

    fn logs(&self, name: &str) -> String {
        self.engine
            .logs()
            .tail(Some(self.id(name)), 1000)
            .iter()
            .map(|l| l.text.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Waits (driven by engine events) until `pred` holds.
    async fn until(&self, what: &str, secs: u64, pred: impl Fn(&Run) -> bool) {
        let mut rx = self.engine.subscribe();
        let ok = tokio::time::timeout(Duration::from_secs(secs), async {
            while !pred(self) {
                let _ = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
            }
        })
        .await;
        if ok.is_err() {
            let states: Vec<String> = self
                .engine
                .plan()
                .tasks
                .iter()
                .map(|t| format!("{}={:?}", t.name, self.engine.status(t.id)))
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

fn pid_alive(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

/// A killed orphan is briefly a zombie until init reaps it, so poll.
async fn gone(pid: i32) -> bool {
    for _ in 0..40 {
        if !pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

fn read_pid(path: &Path) -> i32 {
    std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn dependents_wait_for_ready_and_oneshot_targets_finish() {
    let r = Run::new(
        r#"
tasks:
  db:
    kind: service
    ready_on: accepting connections
    cmd: sleep 0.5; echo "accepting connections"; sleep 60
  migrate: { cmd: echo migrated, depends_on: db }
  seed: { cmd: echo seeded, depends_on: migrate }
"#,
        &["seed"],
    );
    r.until("seed done", 10, |r| r.state("seed") == TaskState::Succeeded)
        .await;
    let db = r.engine.status(r.id("db"));
    let migrate = r.engine.status(r.id("migrate"));
    assert!(
        migrate.started_at.unwrap() >= db.ready_at.unwrap(),
        "migrate started before db was ready"
    );
    assert_eq!(r.state("db"), TaskState::Ready);
    assert!(r.engine.run_status().ready);
    assert_eq!(
        r.engine.run_status().finished,
        None,
        "a running service keeps the run alive"
    );
    r.shutdown().await;
    assert_eq!(r.state("db"), TaskState::Stopped);
}

#[tokio::test]
async fn failures_block_dependents_and_finish_unsuccessfully() {
    let r = Run::new(
        r#"
tasks:
  build: { cmd: "echo compile error >&2; exit 2" }
  test: { cmd: "echo should not run", depends_on: build }
  lint: { cmd: "true" }
"#,
        &["test", "lint"],
    );
    r.until("finished", 10, |r| r.engine.run_status().finished.is_some())
        .await;
    assert_eq!(r.engine.run_status().finished, Some(false));
    assert_eq!(r.state("build"), TaskState::Failed);
    assert_eq!(r.engine.status(r.id("build")).exit_code, Some(2));
    assert_eq!(r.state("test"), TaskState::Blocked);
    assert_eq!(r.state("lint"), TaskState::Succeeded);
    assert!(!r.logs("test").contains("should not run"));

    // Fixing and restarting the failed task unblocks its dependents.
    r.engine.send(Command::Restart(r.id("build")));
    r.until("build re-ran", 10, |r| {
        r.engine.status(r.id("build")).runs == 2
    })
    .await;
    r.shutdown().await;
}

#[tokio::test]
async fn services_restart_with_backoff() {
    let r = Run::new(
        r#"
tasks:
  flaky: { kind: service, restart: on-failure, cmd: "echo up; sleep 0.1; exit 1" }
"#,
        &["flaky"],
    );
    r.until("two restarts", 10, |r| {
        r.engine.status(r.id("flaky")).restarts >= 2
    })
    .await;
    let logs = r.logs("flaky");
    assert!(logs.contains("restarting in 500ms"), "{logs}");
    assert!(logs.contains("restarting in 1.0s"), "{logs}");
    r.shutdown().await;
}

#[tokio::test]
async fn retry_runs_the_before_task_first() {
    let r = Run::new(
        r#"
tasks:
  reset-db: { cmd: touch db }
  migrate:
    cmd: test -f db && echo migrated
    retry: { attempts: 1, before: reset-db }
"#,
        &["migrate"],
    );
    assert_eq!(r.state("reset-db"), TaskState::Idle);
    r.until("migrate done", 10, |r| {
        r.engine.run_status().finished.is_some()
    })
    .await;
    assert_eq!(r.engine.run_status().finished, Some(true));
    assert_eq!(r.state("reset-db"), TaskState::Succeeded);
    assert_eq!(r.engine.status(r.id("migrate")).runs, 2);
    assert!(
        r.logs("migrate")
            .contains("running `reset-db` before retrying")
    );
    r.shutdown().await;
}

#[tokio::test]
async fn watch_reruns_oneshots_and_restarts_services() {
    let r = Run::new(
        r#"
tasks:
  gen: { cmd: "cat src/input.txt", watch: { paths: "src/**/*.txt", debounce: 100ms } }
  server: { kind: service, cmd: "echo serving; sleep 60", watch: { paths: "src", debounce: 100ms } }
"#,
        &["gen", "server"],
    );
    std::fs::create_dir_all(r.path("src")).unwrap();
    std::fs::write(r.path("src/input.txt"), "v1").unwrap();
    std::fs::write(r.path("src/ignored.md"), "x").unwrap();
    r.until("first gen run", 10, |r| r.logs("gen").contains("v1"))
        .await;
    r.until("server ready", 10, |r| {
        r.state("server") == TaskState::Ready
    })
    .await;
    // Give the watcher a moment to register before changing files.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let gen_runs = r.engine.status(r.id("gen")).runs;
    std::fs::write(r.path("src/input.txt"), "v2").unwrap();
    r.until("gen re-ran", 10, |r| r.logs("gen").contains("v2"))
        .await;
    assert!(r.engine.status(r.id("gen")).runs > gen_runs);
    r.until("server restarted", 10, |r| {
        r.engine.status(r.id("server")).runs >= 2
    })
    .await;
    assert!(
        r.logs("server").contains("change detected: src/input.txt"),
        "{}",
        r.logs("server")
    );
    assert_eq!(r.engine.run_status().finished, None);
    r.shutdown().await;
}

#[tokio::test]
async fn ready_timeout_and_fail_on() {
    let r = Run::new(
        r#"
tasks:
  slow: { kind: service, ready_on: never-printed, ready_timeout: 300ms, cmd: sleep 60 }
  noisy: { kind: service, fail_on: "FATAL", cmd: "echo booting; echo 'FATAL: bad config'; sleep 60" }
"#,
        &["slow", "noisy"],
    );
    r.until("both failed", 10, |r| {
        r.state("slow") == TaskState::Failed && r.state("noisy") == TaskState::Failed
    })
    .await;
    assert_eq!(
        r.engine.status(r.id("slow")).message.as_deref(),
        Some("not ready after 300ms")
    );
    assert_eq!(
        r.engine.status(r.id("noisy")).message.as_deref(),
        Some("output matched fail_on")
    );
    r.shutdown().await;
}

#[tokio::test]
async fn restart_tree_restarts_dependents() {
    let r = Run::new(
        r#"
tasks:
  compiler: { kind: service, ready_on: compiled, cmd: "echo compiled; sleep 60" }
  server: { kind: service, depends_on: compiler, cmd: "sleep 60" }
  other: { kind: service, cmd: "sleep 60" }
"#,
        &["server", "other"],
    );
    r.until("all up", 10, |r| {
        r.state("server") == TaskState::Ready && r.state("other") == TaskState::Ready
    })
    .await;
    r.engine.send(Command::RestartTree(r.id("compiler")));
    r.until("tree restarted", 10, |r| {
        r.engine.status(r.id("compiler")).runs == 2
            && r.engine.status(r.id("server")).runs == 2
            && r.state("server") == TaskState::Ready
    })
    .await;
    let compiler = r.engine.status(r.id("compiler"));
    let server = r.engine.status(r.id("server"));
    assert!(server.started_at.unwrap() >= compiler.ready_at.unwrap());
    assert_eq!(r.engine.status(r.id("other")).runs, 1);
    r.shutdown().await;
}

#[tokio::test]
async fn stop_and_start_on_demand() {
    let r = Run::new(
        r#"
tasks:
  base: { cmd: "echo base" }
  tool: { kind: service, depends_on: base, cmd: "sleep 60" }
  main: { kind: service, cmd: "sleep 60" }
  helper: { cmd: "echo helping", depends_on: base }
  user: { cmd: "true", retry: { before: helper } }
"#,
        &["main", "tool", "user"],
    );
    r.until("tool ready", 10, |r| r.state("tool") == TaskState::Ready)
        .await;
    r.engine.send(Command::Stop(r.id("tool")));
    r.until("tool stopped", 10, |r| {
        r.state("tool") == TaskState::Stopped
    })
    .await;
    assert_eq!(r.state("helper"), TaskState::Idle);
    r.engine.send(Command::Start(r.id("helper")));
    r.until("helper ran", 10, |r| {
        r.state("helper") == TaskState::Succeeded
    })
    .await;
    r.engine.send(Command::Start(r.id("tool")));
    r.until("tool back", 10, |r| r.state("tool") == TaskState::Ready)
        .await;
    r.shutdown().await;
}

#[tokio::test]
async fn shutdown_kills_the_whole_process_group() {
    let r = Run::new(
        r#"
tasks:
  spawner:
    kind: service
    stop_timeout: 500ms
    cmd: |
      sleep 300 & echo $! > child.pid
      (trap '' TERM; exec sleep 300) & echo $! > stubborn.pid
      echo started
      wait
"#,
        &["spawner"],
    );
    r.until("pids written", 10, |r| {
        r.logs("spawner").contains("started")
    })
    .await;
    let child = read_pid(&r.path("child.pid"));
    let stubborn = read_pid(&r.path("stubborn.pid"));
    assert!(pid_alive(child) && pid_alive(stubborn));
    r.shutdown().await;
    assert!(gone(child).await, "background child survived shutdown");
    assert!(
        gone(stubborn).await,
        "SIGTERM-ignoring grandchild survived shutdown"
    );
}

#[tokio::test]
async fn shutdown_stops_dependents_first() {
    let r = Run::new(
        r#"
tasks:
  db: { kind: service, ready_on: up, cmd: "trap 'echo db-stop >> order; exit 0' TERM; echo up; while :; do sleep 0.05; done" }
  api: { kind: service, ready_on: up, depends_on: db, cmd: "trap 'sleep 0.3; echo api-stop >> order; exit 0' TERM; echo up; while :; do sleep 0.05; done" }
"#,
        &["api"],
    );
    r.until("api ready", 10, |r| r.state("api") == TaskState::Ready)
        .await;
    r.shutdown().await;
    let order = std::fs::read_to_string(r.path("order"))
        .unwrap_or_else(|e| panic!("{e}\napi:\n{}\ndb:\n{}", r.logs("api"), r.logs("db")));
    assert_eq!(order.lines().collect::<Vec<_>>(), ["api-stop", "db-stop"]);
}
