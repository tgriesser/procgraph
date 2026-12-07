use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use procgraph::logs::LogStore;
use procgraph::metrics::{History, Usage};
use procgraph::ui::tui::{Action, App, Overlay, Snapshot, draw};
use procgraph::{Command, Config, Engine, Plan, RunStatus, Selection, TaskState, TaskStatus, plan};
use ratatui::{Terminal, backend::TestBackend};
use std::time::Duration;

const YAML: &str = r#"
tasks:
  setup: { cmd: "echo preparing; echo done" }
  server:
    kind: service
    depends_on: setup
    ready_on: listening
    cmd: |
      printf '\033[32mlistening\033[0m on :3000\n'; sleep 30
  broken: { cmd: "echo boom >&2; exit 3" }
  after-broken: { cmd: "true", depends_on: broken }
targets:
  default:
    tasks: [server, after-broken]
    ready_message: Ready at http://localhost:3000
"#;

fn render(app: &mut App, engine: &Engine, w: u16, h: u16) -> String {
    render_with(app, engine, w, h, None)
}

fn render_with(
    app: &mut App,
    engine: &Engine,
    w: u16,
    h: u16,
    metrics: Option<&History>,
) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    let statuses = engine.statuses();
    let run = engine.run_status();
    let snap = Snapshot {
        plan: &engine.plan(),
        statuses: &statuses,
        run: &run,
        logs: engine.logs(),
        metrics,
    };
    term.draw(|f| draw(f, app, &snap)).unwrap();
    let buf = term.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn key(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

#[tokio::test]
async fn renders_tasks_logs_and_overlays() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let cfg = Config::from_str(YAML, base.join("procgraph.yaml"), base).unwrap();
    let plan = plan::resolve(&cfg, &Selection::default()).unwrap();
    let engine = Engine::start(plan).unwrap();
    let server = engine.plan().task_by_name("server").unwrap().id;
    let blocked = engine.plan().task_by_name("after-broken").unwrap().id;
    let mut rx = engine.subscribe();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let st = engine.statuses();
            if st[server].state == TaskState::Ready && st[blocked].state == TaskState::Blocked {
                break;
            }
            let _ = rx.recv().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("tasks never settled: {:#?}", engine.statuses()));

    let mut app = App::new(&engine.plan(), Some("http://127.0.0.1:4545".into()));
    let screen = render(&mut app, &engine, 110, 16);
    println!("{screen}");
    assert!(
        !screen.contains("Ready at"),
        "a failed root keeps the target from being ready\n{screen}"
    );
    assert!(screen.contains("http://127.0.0.1:4545"), "{screen}");
    assert!(screen.contains("✗ broken"), "{screen}");
    assert!(screen.contains("⊘ after-broken"), "{screen}");
    assert!(screen.contains("1 failed"), "{screen}");

    // Select the server and look at its (ANSI-stripped) output.
    while app.selected_task() != Some(server) {
        let statuses = engine.statuses();
        let run = engine.run_status();
        let snap = Snapshot {
            plan: &engine.plan(),
            statuses: &statuses,
            run: &run,
            logs: engine.logs(),
            metrics: None,
        };
        app.on_key(key(KeyCode::Down), &snap);
    }
    let screen = render(&mut app, &engine, 110, 16);
    println!("{screen}");
    assert!(screen.contains("listening on :3000"), "{screen}");
    assert!(screen.contains("server ready"), "{screen}");

    // Keys map onto engine commands.
    let statuses = engine.statuses();
    let run = engine.run_status();
    let snap = Snapshot {
        plan: &engine.plan(),
        statuses: &statuses,
        run: &run,
        logs: engine.logs(),
        metrics: None,
    };
    assert_eq!(
        app.on_key(key(KeyCode::Char('r')), &snap),
        Some(Action::Send(Command::Restart(server)))
    );
    assert_eq!(
        app.on_key(key(KeyCode::Char('s')), &snap),
        Some(Action::Send(Command::Stop(server)))
    );
    assert_eq!(
        app.on_key(key(KeyCode::Char('R')), &snap),
        Some(Action::Send(Command::RestartTree(server)))
    );
    app.on_key(key(KeyCode::Char('/')), &snap);
    for c in "nomatch".chars() {
        app.on_key(key(KeyCode::Char(c)), &snap);
    }
    app.on_key(key(KeyCode::Enter), &snap);
    assert_eq!(app.search.as_deref(), Some("nomatch"));
    assert!(render(&mut app, &engine, 110, 16).contains("no matching lines"));

    app.on_key(key(KeyCode::Char('i')), &snap);
    assert_eq!(app.overlay, Overlay::Info);
    let screen = render(&mut app, &engine, 110, 30);
    println!("{screen}");
    assert!(screen.contains("depends on  setup"), "{screen}");

    app.on_key(key(KeyCode::Char('d')), &snap);
    let screen = render(&mut app, &engine, 110, 20);
    println!("{screen}");
    assert!(screen.contains("dependency graph"), "{screen}");

    app.on_key(key(KeyCode::Esc), &snap); // closes the overlay
    app.on_key(key(KeyCode::Esc), &snap); // clears the search
    assert_eq!(app.search, None);
    app.on_key(key(KeyCode::Char('a')), &snap);
    let screen = render(&mut app, &engine, 110, 16);
    println!("{screen}");
    assert!(screen.contains("all tasks"), "{screen}");
    assert!(screen.contains("broken │ boom"), "{screen}");

    let ctrl_r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
    assert_eq!(app.on_key(ctrl_r, &snap), Some(Action::Reload));
    assert_eq!(
        app.on_key(key(KeyCode::Char('w')), &snap),
        Some(Action::OpenWeb)
    );

    // After a reload renumbers tasks, the selection follows the task by name and the footer
    // shows the result.
    let shifted = YAML.replace("tasks:\n", "tasks:\n  extra: { cmd: \"true\" }\n");
    let cfg2 = Config::from_str(&shifted, cfg.path.clone(), cfg.base_dir.clone()).unwrap();
    let all = Selection {
        all: true,
        ..Default::default()
    };
    let renumbered = plan::resolve(&cfg2, &all).unwrap();
    assert_ne!(renumbered.task_by_name("server").unwrap().id, server);
    app.selected = app.order.iter().position(|&id| id == server).unwrap();
    app.on_reload(&engine.plan(), &renumbered);
    assert_eq!(
        renumbered.tasks[app.selected_task().unwrap()].name,
        "server"
    );
    app.on_reload(&renumbered, &engine.plan());
    assert_eq!(app.selected_task(), Some(server));
    app.flash("config reloaded: +0 −0 ~1".into(), false);
    assert!(render(&mut app, &engine, 110, 16).contains("config reloaded: +0 −0 ~1"));

    assert_eq!(
        app.on_key(key(KeyCode::Char('q')), &snap),
        Some(Action::Quit)
    );
    engine.send(Command::Shutdown);
    tokio::time::timeout(Duration::from_secs(10), engine.wait_stopped())
        .await
        .unwrap();
}

#[tokio::test]
async fn renders_resource_usage() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let cfg = Config::from_str(YAML, base.join("procgraph.yaml"), base).unwrap();
    let engine = Engine::start(plan::resolve(&cfg, &Selection::default()).unwrap()).unwrap();
    let mut history = History::default();
    let usage = |cpu, mb: u64| Some(Usage { cpu, rss: mb << 20 });
    history.times = (1..=4).collect();
    history.tasks.insert(
        "server".into(),
        [None, usage(50.0, 100), usage(100.0, 120), usage(12.0, 140)].into(),
    );

    let mut app = App::new(&engine.plan(), None);
    let screen = render_with(&mut app, &engine, 110, 16, Some(&history));
    println!("{screen}");
    let row = screen.lines().find(|l| l.contains("server")).unwrap();
    assert!(row.contains(" 12%  140M"), "{row}");
    assert!(
        screen.contains(&format!("cpu 12%/{}% · mem 140M", history.cores * 100)),
        "{screen}"
    );

    let server = app
        .order
        .iter()
        .position(|&id| engine.plan().tasks[id].name == "server")
        .unwrap();
    app.selected = server;
    app.overlay = Overlay::Info;
    let screen = render_with(&mut app, &engine, 110, 30, Some(&history));
    println!("{screen}");
    assert!(
        screen.contains(" ▅█▂  12%  peak 100% · last 4.0s"),
        "{screen}"
    );
    assert!(screen.contains(" ▆▇█  140M  peak 140M"), "{screen}");

    engine.send(Command::ForceShutdown);
    engine.wait_stopped().await;
}

/// A plan and statuses for driving `App::on_key` without running anything.
struct Fixture {
    plan: Plan,
    statuses: Vec<TaskStatus>,
    run: RunStatus,
    logs: LogStore,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::with(YAML)
    }

    fn with(yaml: &str) -> Fixture {
        let base = std::env::temp_dir();
        let cfg = Config::from_str(yaml, base.join("procgraph.yaml"), base).unwrap();
        let plan = plan::resolve(&cfg, &Selection::default()).unwrap();
        let n = plan.tasks.len();
        Fixture {
            statuses: (0..n).map(|_| status(TaskState::Running)).collect(),
            logs: LogStore::new(n),
            run: RunStatus::default(),
            plan,
        }
    }

    fn snap(&self) -> Snapshot<'_> {
        Snapshot {
            plan: &self.plan,
            statuses: &self.statuses,
            run: &self.run,
            logs: &self.logs,
            metrics: None,
        }
    }

    fn app(&self) -> App {
        App::new(&self.plan, None)
    }
}

fn status(state: TaskState) -> TaskStatus {
    TaskStatus {
        state,
        pid: None,
        ports: vec![],
        runs: 0,
        restarts: 0,
        exit_code: None,
        started_at: None,
        ready_at: None,
        ended_at: None,
        message: None,
    }
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn chars(app: &mut App, snap: &Snapshot, text: &str) {
    for c in text.chars() {
        assert_eq!(app.on_key(key(KeyCode::Char(c)), snap), None);
    }
}

#[test]
fn search_input_editing() {
    let fx = Fixture::new();
    let snap = fx.snap();
    let mut app = fx.app();

    app.on_key(key(KeyCode::Char('/')), &snap);
    // While typing, command keys are text: no quit, restart or reload.
    chars(&mut app, &snap, "qrx");
    assert_eq!(app.on_key(ctrl('r'), &snap), None);
    assert_eq!(app.input.as_deref(), Some("qrxr"));
    app.on_key(key(KeyCode::Backspace), &snap);
    app.on_key(key(KeyCode::Backspace), &snap);
    assert_eq!(app.input.as_deref(), Some("qr"));
    app.on_key(key(KeyCode::Left), &snap);
    assert_eq!(app.input.as_deref(), Some("qr"), "other keys are ignored");
    app.scroll = 5;
    app.on_key(key(KeyCode::Enter), &snap);
    assert_eq!(
        (app.input.as_deref(), app.search.as_deref()),
        (None, Some("qr"))
    );
    assert_eq!(app.scroll, 0);

    // `/` starts from the current search; Esc abandons the edit and keeps it.
    app.on_key(key(KeyCode::Char('/')), &snap);
    assert_eq!(app.input.as_deref(), Some("qr"));
    chars(&mut app, &snap, "zz");
    app.on_key(key(KeyCode::Esc), &snap);
    assert_eq!(
        (app.input.as_deref(), app.search.as_deref()),
        (None, Some("qr"))
    );

    // Submitting an empty search clears it.
    app.on_key(key(KeyCode::Char('/')), &snap);
    app.on_key(key(KeyCode::Backspace), &snap);
    app.on_key(key(KeyCode::Backspace), &snap);
    app.on_key(key(KeyCode::Backspace), &snap);
    app.on_key(key(KeyCode::Enter), &snap);
    assert_eq!(app.search, None);

    // Ctrl-C quits even mid-edit.
    app.on_key(key(KeyCode::Char('/')), &snap);
    assert_eq!(app.on_key(ctrl('c'), &snap), Some(Action::Quit));
    assert!(app.quitting);
}

#[test]
fn overlay_keys() {
    let fx = Fixture::new();
    let snap = fx.snap();
    let mut app = fx.app();
    let press = |app: &mut App, c: KeyCode| {
        assert_eq!(app.on_key(key(c), &snap), None, "{c:?}");
        app.overlay
    };

    assert_eq!(press(&mut app, KeyCode::Char('?')), Overlay::Help);
    assert_eq!(press(&mut app, KeyCode::Char('?')), Overlay::None);
    assert_eq!(press(&mut app, KeyCode::Enter), Overlay::Info);
    assert_eq!(press(&mut app, KeyCode::Char('i')), Overlay::None);
    assert_eq!(press(&mut app, KeyCode::Char('d')), Overlay::Graph);
    // With one open, the other overlay keys switch to theirs or close it again.
    assert_eq!(press(&mut app, KeyCode::Char('?')), Overlay::Help);
    assert_eq!(press(&mut app, KeyCode::Char('i')), Overlay::Info);
    assert_eq!(press(&mut app, KeyCode::Char('d')), Overlay::Graph);
    assert_eq!(press(&mut app, KeyCode::Char('d')), Overlay::None);

    // Arrows still move the selection under an overlay; other keys do nothing.
    press(&mut app, KeyCode::Char('i'));
    let n = app.order.len();
    for (c, want) in [
        (KeyCode::Down, 1),
        (KeyCode::Char('j'), 2),
        (KeyCode::Char('k'), 1),
        (KeyCode::Up, 0),
        (KeyCode::Up, n - 1),
        (KeyCode::Char('r'), n - 1),
    ] {
        assert_eq!(press(&mut app, c), Overlay::Info);
        assert_eq!(app.selected, want, "{c:?}");
    }

    // `q` and Enter close an overlay instead of quitting or toggling.
    for close in [KeyCode::Esc, KeyCode::Char('q'), KeyCode::Enter] {
        app.overlay = Overlay::Help;
        assert_eq!(press(&mut app, close), Overlay::None, "{close:?}");
    }
    assert!(!app.quitting);
}

#[test]
fn scrolling() {
    let fx = Fixture::new();
    let snap = fx.snap();
    let mut app = fx.app();
    app.page = 20;
    let press = |app: &mut App, k: KeyEvent| {
        assert_eq!(app.on_key(k, &snap), None);
        app.scroll
    };

    assert_eq!(press(&mut app, key(KeyCode::PageUp)), 20);
    assert_eq!(press(&mut app, ctrl('u')), 30);
    assert_eq!(press(&mut app, ctrl('d')), 20);
    assert_eq!(press(&mut app, key(KeyCode::PageDown)), 0);
    assert_eq!(
        press(&mut app, key(KeyCode::PageDown)),
        0,
        "stops at the newest line"
    );
    assert_eq!(press(&mut app, ctrl('u')), 10);
    assert_eq!(press(&mut app, key(KeyCode::End)), 0);
    assert_eq!(press(&mut app, key(KeyCode::Home)), usize::MAX / 2);
    assert_eq!(press(&mut app, key(KeyCode::Char('f'))), 0);
    assert_eq!(
        app.overlay,
        Overlay::None,
        "ctrl-d scrolls rather than opening the graph"
    );

    // Switching what's shown jumps back to the newest output.
    for k in [
        key(KeyCode::Char('a')),
        key(KeyCode::Tab),
        key(KeyCode::Down),
        key(KeyCode::Esc),
    ] {
        press(&mut app, key(KeyCode::PageUp));
        assert_eq!(press(&mut app, k), 0, "{k:?}");
    }
}

#[test]
fn task_commands() {
    let mut fx = Fixture::new();
    let mut app = fx.app();
    let task = app.selected_task().unwrap();

    for state in [
        TaskState::Running,
        TaskState::Ready,
        TaskState::Waiting,
        TaskState::Restarting,
    ] {
        fx.statuses[task] = status(state);
        assert_eq!(
            app.on_key(key(KeyCode::Char('s')), &fx.snap()),
            Some(Action::Send(Command::Stop(task))),
            "{state:?}"
        );
    }
    for state in [
        TaskState::Idle,
        TaskState::Blocked,
        TaskState::Skipped,
        TaskState::Succeeded,
        TaskState::Failed,
        TaskState::Stopping,
        TaskState::Stopped,
    ] {
        fx.statuses[task] = status(state);
        assert_eq!(
            app.on_key(key(KeyCode::Char('s')), &fx.snap()),
            Some(Action::Send(Command::Start(task))),
            "{state:?}"
        );
    }

    let snap = fx.snap();
    app.scroll = 7;
    assert_eq!(
        app.on_key(key(KeyCode::Char('c')), &snap),
        Some(Action::ClearLogs(Some(task)))
    );
    assert_eq!(app.scroll, 0);
    app.on_key(key(KeyCode::Char('a')), &snap);
    assert_eq!(
        app.on_key(key(KeyCode::Char('c')), &snap),
        Some(Action::ClearLogs(None)),
        "the all-tasks view clears everything"
    );
    assert_eq!(
        app.on_key(key(KeyCode::Char('w')), &snap),
        Some(Action::OpenWeb)
    );
    assert_eq!(app.on_key(key(KeyCode::Char('x')), &snap), None);
    assert!(!app.quitting);
    assert_eq!(
        app.on_key(key(KeyCode::Char('q')), &snap),
        Some(Action::Quit)
    );
    assert!(app.quitting);
}

#[test]
fn keys_work_with_no_tasks() {
    let fx = Fixture::with("tasks: {}\ntargets: { default: [] }\n");
    let snap = fx.snap();
    let mut app = fx.app();
    let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
    for c in ['j', 'k', 'f', 'a', '?', '?', 'i', 'i', 'd', 'd'] {
        assert_eq!(app.on_key(key(KeyCode::Char(c)), &snap), None, "{c}");
        term.draw(|f| draw(f, &mut app, &snap)).unwrap();
    }
    for c in ['s', 'r', 'R'] {
        assert_eq!(app.on_key(key(KeyCode::Char(c)), &snap), None, "{c}");
    }
    assert_eq!(
        app.on_key(key(KeyCode::Char('w')), &snap),
        Some(Action::OpenWeb)
    );
    assert_eq!(
        app.on_key(key(KeyCode::Char('q')), &snap),
        Some(Action::Quit)
    );
}
