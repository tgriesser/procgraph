use procgraph::{Command, Config, Engine, Selection, TaskState, plan};
use std::time::{Duration, Instant};

struct Run {
    engine: Engine,
    _dir: tempfile::TempDir,
}

impl Run {
    fn new(yaml: &str) -> Run {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let cfg = Config::from_str(yaml, base.join("procgraph.yaml"), base.clone()).unwrap();
        let engine = Engine::start(plan::resolve(&cfg, &Selection::default()).unwrap()).unwrap();
        Run { engine, _dir: dir }
    }

    fn id(&self, name: &str) -> usize {
        self.engine.plan().task_by_name(name).unwrap().id
    }

    fn state(&self, name: &str) -> TaskState {
        self.engine.status(self.id(name)).state
    }

    fn runs(&self, name: &str) -> u32 {
        self.engine.status(self.id(name)).runs
    }

    fn logs(&self, name: &str) -> String {
        self.engine
            .logs()
            .tail(Some(self.id(name)), 200)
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
                .map(|t| {
                    format!(
                        "{}={:?}\n{}",
                        t.name,
                        view.statuses[t.id],
                        self.logs(&t.name)
                    )
                })
                .collect();
            panic!("timed out waiting for {what}:\n{}", states.join("\n"));
        }
    }

    async fn shutdown(&self) {
        self.engine.send(Command::Shutdown);
        tokio::time::timeout(Duration::from_secs(10), self.engine.wait_stopped())
            .await
            .expect("shutdown hung");
    }
}

#[tokio::test]
async fn shell_only_expansions_reach_the_shell() {
    let r = Run::new(
        r#"
settings: { shell: [bash, -c] }
tasks:
  arrays:
    matrix: { x: [one] }
    cmd: 'arr=(a b c); echo "n=${#arr[@]} all=${arr[*]} x=${x} up=${HOME:+set}"'
targets:
  default: [arrays]
"#,
    );
    r.until("done", 10, |r| {
        r.state("arrays:one") == TaskState::Succeeded
    })
    .await;
    assert!(r.logs("arrays:one").contains("n=3 all=a b c x=one up=set"));
    r.shutdown().await;
}

#[tokio::test]
async fn stdin_stays_open_while_the_task_runs() {
    let r = Run::new(
        r#"
tasks:
  # Prints "eof" (spelled so it isn't in the echoed command line) once stdin closes.
  reader: { kind: service, cmd: "cat; echo EOF | tr A-Z a-z" }
targets:
  default: [reader]
"#,
    );
    r.until("ready", 10, |r| r.state("reader") == TaskState::Ready)
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.state("reader"), TaskState::Ready);
    assert!(!r.logs("reader").contains("eof"));
    r.shutdown().await;
}

#[tokio::test]
async fn a_service_that_exits_before_it_is_ready_fails() {
    let r = Run::new(
        r#"
tasks:
  quits: { kind: service, cmd: "echo starting; exit 0", ready_on: listening }
  retried: { kind: service, cmd: "exit 0", ready_on: listening, restart: on-failure }
  after: { cmd: echo after, depends_on: quits }
targets:
  default: [after, retried]
"#,
    );
    r.until("failure", 10, |r| r.state("quits") == TaskState::Failed)
        .await;
    assert!(
        r.logs("quits")
            .contains("exited with code 0 before becoming ready")
    );
    assert_eq!(r.state("after"), TaskState::Blocked);
    r.until("restart", 10, |r| r.runs("retried") >= 2).await;
    r.shutdown().await;
}

#[tokio::test]
async fn tty_tasks_run_on_a_terminal() {
    let r = Run::new(
        r#"
tasks:
  term:
    tty: true
    cmd: |
      [ -t 0 ] && [ -t 1 ] && [ -t 2 ] && echo all-tty
      echo "size $(stty size)"
      echo to-stderr >&2
      exit 3
  plain: { cmd: "[ -t 1 ] || echo not-a-tty" }
targets:
  default: [term, plain]
"#,
    );
    r.until("both done", 10, |r| {
        r.state("term") == TaskState::Failed && r.state("plain") == TaskState::Succeeded
    })
    .await;
    let logs = r.logs("term");
    assert!(logs.contains("all-tty"), "{logs}");
    assert!(logs.contains("size 40 120"), "{logs}");
    assert!(logs.contains("to-stderr"), "{logs}");
    assert!(logs.contains("exited with code 3"), "{logs}");
    assert!(r.logs("plain").contains("not-a-tty"));
    r.shutdown().await;
}

#[tokio::test]
async fn tty_services_stop_cleanly() {
    let r = Run::new(
        r#"
tasks:
  svc: { kind: service, tty: true, cmd: "echo up; sleep 30", ready_on: up }
targets:
  default: [svc]
"#,
    );
    r.until("ready", 10, |r| r.state("svc") == TaskState::Ready)
        .await;
    r.engine.send(Command::Stop(r.id("svc")));
    r.until("stopped", 10, |r| r.state("svc") == TaskState::Stopped)
        .await;
    r.engine.send(Command::Start(r.id("svc")));
    r.until("ready again", 10, |r| {
        r.state("svc") == TaskState::Ready && r.runs("svc") == 2
    })
    .await;
    let started = Instant::now();
    r.shutdown().await;
    assert!(started.elapsed() < Duration::from_secs(3));
}
