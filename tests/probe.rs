use procgraph::ports::{self, Port};
use procgraph::{Command, Config, Engine, Selection, TaskState, plan};
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Run {
    engine: Engine,
    base: PathBuf,
    _dir: tempfile::TempDir,
}

impl Run {
    fn new(yaml: &str) -> Run {
        Run::with_dir(yaml, None)
    }

    /// `dir` is created before the engine starts, so a watch on it is live from the start.
    fn with_dir(yaml: &str, dir_to_create: Option<&str>) -> Run {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        if let Some(d) = dir_to_create {
            std::fs::create_dir_all(base.join(d).join("old")).unwrap();
            std::fs::write(base.join(d).join("old/stale.txt"), "x").unwrap();
        }
        let cfg = Config::from_str(yaml, base.join("procgraph.yaml"), base.clone()).unwrap();
        let engine = Engine::start(plan::resolve(&cfg, &Selection::default()).unwrap()).unwrap();
        Run {
            engine,
            base,
            _dir: dir,
        }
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
                .map(|t| format!("{}={:?}", t.name, view.statuses[t.id]))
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

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Accepts connections (answering HTTP 200) on `port` after `delay`, until the test ends.
fn listen_later(port: u16, delay: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        for stream in listener.incoming().flatten() {
            use std::io::{Read, Write};
            let mut stream = stream;
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        }
    });
}

#[tokio::test]
async fn wait_only_task_holds_dependents_until_the_port_opens() {
    let port = free_port();
    let r = Run::new(&format!(
        r#"
tasks:
  db: {{ ready_when: {{ tcp: "{port}", interval: 100ms }} }}
  migrate: {{ cmd: echo migrated, depends_on: db }}
targets:
  default: [migrate]
"#
    ));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.state("db"), TaskState::Running);
    assert_eq!(r.state("migrate"), TaskState::Waiting);
    listen_later(port, Duration::ZERO);
    r.until("migrate", 10, |r| {
        r.state("migrate") == TaskState::Succeeded
    })
    .await;
    assert_eq!(r.state("db"), TaskState::Succeeded);
    assert!(
        r.logs("db")
            .contains(&format!("tcp 127.0.0.1:{port} is up"))
    );
    r.shutdown().await;
}

#[tokio::test]
async fn service_needs_both_ready_on_and_ready_when() {
    let port = free_port();
    let r = Run::new(&format!(
        r#"
tasks:
  api:
    kind: service
    cmd: echo booted; sleep 30
    ready_on: booted
    ready_when: {{ http: "http://127.0.0.1:{port}/health", interval: 100ms }}
targets:
  default: [api]
"#
    ));
    r.until("boot line", 10, |r| r.logs("api").contains("booted"))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        r.state("api"),
        TaskState::Running,
        "the check hasn't passed yet"
    );
    listen_later(port, Duration::ZERO);
    r.until("ready", 10, |r| r.state("api") == TaskState::Ready)
        .await;
    r.shutdown().await;
}

#[tokio::test]
async fn oneshot_waits_for_its_check_after_exiting() {
    let r = Run::new(
        r#"
tasks:
  up:
    cmd: (sleep 0.6; touch marker) & echo started
    ready_when: { cmd: test -f marker, interval: 100ms }
  after: { cmd: echo after, depends_on: up }
targets:
  default: [after]
"#,
    );
    r.until("up exited", 10, |r| r.logs("up").contains("waiting for"))
        .await;
    assert_eq!(r.state("up"), TaskState::Running);
    assert_eq!(r.state("after"), TaskState::Waiting);
    r.until("after", 10, |r| r.state("after") == TaskState::Succeeded)
        .await;
    assert_eq!(r.state("up"), TaskState::Succeeded);
    r.shutdown().await;
}

#[tokio::test]
async fn checks_time_out_and_wait_only_tasks_stop_cleanly() {
    let r = Run::new(&format!(
        r#"
tasks:
  never: {{ ready_when: {{ tcp: "{}" }}, ready_timeout: 400ms }}
  waiting: {{ ready_when: {{ tcp: "{}" }} }}
targets:
  default: [never, waiting]
"#,
        free_port(),
        free_port()
    ));
    r.until("timeout", 10, |r| r.state("never") == TaskState::Failed)
        .await;
    assert!(r.logs("never").contains("not ready after 400ms"));

    r.engine.send(Command::Stop(r.id("waiting")));
    r.until("stopped", 10, |r| r.state("waiting") == TaskState::Stopped)
        .await;
    r.engine.send(Command::Start(r.id("waiting")));
    r.until("waiting again", 10, |r| {
        r.state("waiting") == TaskState::Running && r.runs("waiting") == 2
    })
    .await;
    let started = Instant::now();
    r.shutdown().await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(r.state("waiting"), TaskState::Stopped);
}

#[tokio::test]
async fn writes_from_before_a_run_dont_retrigger_it() {
    // `gen` cleans out and writes into the directory `consume` watches, then `consume` starts.
    // The watcher reports those writes after `consume` has already run on them (like a
    // compiler's output reaching a task that watches it), so they mustn't re-run it.
    let r = Run::with_dir(
        r#"
tasks:
  gen: { cmd: "rm -rf out/old && sleep 0.3 && for i in 1 2 3 4 5; do echo $i > out/f$i.txt; done" }
  consume:
    cmd: cat out/*.txt | wc -l
    depends_on: gen
    watch: { paths: out, debounce: 200ms }
targets:
  default: [consume]
"#,
        Some("out"),
    );
    r.until("first run", 10, |r| {
        r.state("consume") == TaskState::Succeeded
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(r.runs("consume"), 1, "{}", r.logs("consume"));

    // A real change still re-runs it.
    std::fs::write(r.base.join("out/f1.txt"), "changed").unwrap();
    r.until("rebuild", 10, |r| r.runs("consume") == 2).await;
    r.shutdown().await;
}

#[tokio::test]
async fn reports_ports_a_task_listens_on() {
    if std::process::Command::new("lsof")
        .arg("-v")
        .output()
        .is_err()
    {
        eprintln!("skipping: lsof isn't installed");
        return;
    }
    let port = free_port();
    // The listener is a grandchild of the task's shell; it's found by process group.
    let r = Run::new(&format!(
        r#"
tasks:
  web:
    kind: service
    cmd: |
      (perl -MIO::Socket::INET -e 'my $s = IO::Socket::INET->new(LocalAddr => "127.0.0.1", LocalPort => {port}, Listen => 1) or die $!; sleep 60') & wait
targets:
  default: [web]
"#
    ));
    let id = r.id("web");
    r.until("port", 15, |r| {
        r.engine.status(id).ports
            == vec![Port {
                number: port,
                debugger: false,
            }]
    })
    .await;
    r.engine.send(Command::Stop(id));
    r.until("stopped", 10, |r| r.state("web") == TaskState::Stopped)
        .await;
    assert!(r.engine.status(id).ports.is_empty());
    r.shutdown().await;
}

#[tokio::test]
async fn recognizes_a_node_debugger_port() {
    let have = |cmd: &str| {
        std::process::Command::new(cmd)
            .arg("--version")
            .output()
            .is_ok()
    };
    if !have("lsof") || !have("node") {
        eprintln!("skipping: needs lsof and node");
        return;
    }
    let port = free_port();
    let r = Run::new(&format!(
        r#"
tasks:
  api:
    kind: service
    cmd: node --inspect=127.0.0.1:{port} -e "setInterval(() => {{}}, 1000)"
targets:
  default: [api]
"#
    ));
    let id = r.id("api");
    r.until("debugger port", 15, |r| {
        r.engine.status(id).ports
            == vec![Port {
                number: port,
                debugger: true,
            }]
    })
    .await;
    let devtools = ports::devtools(port).await.expect("a target");
    let ws = format!("ws=127.0.0.1:{port}/");
    assert!(devtools.native.starts_with("devtools://devtools/bundled/"));
    assert!(devtools.native.contains(&ws), "{}", devtools.native);
    assert!(
        devtools
            .frontend
            .starts_with("https://chrome-devtools-frontend.appspot.com/serve_rev/@"),
        "{}",
        devtools.frontend
    );
    assert!(devtools.frontend.contains(&ws), "{}", devtools.frontend);
    r.shutdown().await;
}
